//! Platform-independent client logic shared by the browser app, the CLI and
//! the agent gateway. No I/O happens here: callers move the
//! request/response types over HTTP or WebSocket and feed results back in.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::comments::{self, CommentError, CommentLog, Signed};
use crate::crypto::{CryptoError, Purpose};
use crate::doc::{DocError, IndexDoc, NoteDoc, Picture};
use crate::keys::{
    self, AccountPq, AccountPublic, AccountSecret, DeviceKey, Recipient, RecoveryKey, VaultKey,
    VaultKeyring, wrap_account_for_device, wrap_vault_key,
};
use crate::memberlog;
use crate::protocol::*;
use crate::random_id;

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

// ---------------------------------------------------------------- accounts

/// Everything produced when a person sets up encryption on their first device.
pub struct AccountBootstrap {
    pub account: AccountSecret,
    pub device: DeviceKey,
    pub device_id: String,
    pub recovery: RecoveryKey,
    pub request: AccountSetupRequest,
}

/// With `pq` (the server takes post-quantum keys, #77): the account's
/// post-quantum keys from the start, a first device with a KEM key, and its
/// approval signed with both halves (#79; a server that doesn't check them
/// ignores the second).
pub fn bootstrap_account(user_id: &str, device_name: &str, pq: bool) -> Result<AccountBootstrap> {
    let account = AccountSecret::generate();
    let (device, registration) = new_device(device_name, pq);
    let device_id = registration.device_id.clone();
    let recovery = RecoveryKey::generate();
    // Its post-quantum keys go with this request: the first device's
    // approval is signed with both halves then (#79).
    let approval = approve_device(
        &account,
        user_id,
        &device_id,
        &device.public,
        device.kem_public(),
        pq,
    )?;
    let request = AccountSetupRequest {
        key: PublicAccountKey::new(
            user_id,
            1,
            &account.public(),
            &account.sign_account_key(user_id, 1),
        ),
        pq_keys: pq.then(|| pq_keys(&account, user_id)),
        recovery_envelope: Some(recovery.wrap_account(&account, user_id)),
        device: Some(FirstDevice {
            registration,
            account_envelope: approval.account_envelope,
            approval_signature: approval.signature,
            pq_signature: approval.pq_signature,
        }),
    };
    Ok(AccountBootstrap {
        account,
        device,
        device_id,
        recovery,
        request,
    })
}

/// Account setup for an agent identity: keys only, no device or recovery;
/// with `pq`, its post-quantum keys too.
pub fn bootstrap_agent(agent_id: &str, pq: bool) -> (AccountSecret, AccountSetupRequest) {
    let account = AccountSecret::generate();
    let request = AccountSetupRequest {
        key: PublicAccountKey::new(
            agent_id,
            1,
            &account.public(),
            &account.sign_account_key(agent_id, 1),
        ),
        pq_keys: pq.then(|| pq_keys(&account, agent_id)),
        recovery_envelope: None,
        device: None,
    };
    (account, request)
}

/// The account's post-quantum keys with their signatures, to publish
/// (`PUT /me/pq-keys`, #77, #78).
pub fn pq_keys(account: &AccountSecret, user_id: &str) -> AccountPqKeys {
    AccountPqKeys::new(user_id, account.sign_pq_keys(user_id))
}

/// A new (pending) device: its keys and registration request; with `pq`
/// (the server takes KEM keys), a KEM key too, which its approval and code
/// then cover.
pub fn new_device(device_name: &str, pq: bool) -> (DeviceKey, DeviceRegistration) {
    let mut device = DeviceKey::generate();
    if !pq {
        device.kem = None;
    }
    let reg = DeviceRegistration {
        device_id: random_id(),
        name: device_name.to_string(),
        enc_public: device.public.to_vec(),
        kem_public: device.kem_public().map(<[u8]>::to_vec),
    };
    (device, reg)
}

/// Approve a pending device (run on a device that holds the account secret,
/// or on the new device itself after unlocking with the recovery key). A
/// device with a KEM key (`device_kem_public`, as registered) is approved
/// with it and gets a version 2 box. With `hybrid` (the server has the
/// account's post-quantum keys, #79), signed with both halves.
pub fn approve_device(
    account: &AccountSecret,
    user_id: &str,
    device_id: &str,
    device_public: &[u8],
    device_kem_public: Option<&[u8]>,
    hybrid: bool,
) -> Result<ActivateDeviceRequest> {
    let pk: [u8; 32] = device_public
        .try_into()
        .map_err(|_| EngineError::Invalid("device key must be 32 bytes".into()))?;
    let (recipient, statement) = match device_kem_public {
        Some(kem) => {
            crate::crypto::check_kem_public(kem)?;
            (
                Recipient::Kem(kem),
                keys::device_approval_statement_v2(
                    user_id,
                    device_id,
                    &pk,
                    crate::crypto::KEM_SUITE,
                    kem,
                ),
            )
        }
        None => (
            Recipient::X25519(&pk),
            keys::device_approval_statement(user_id, device_id, &pk),
        ),
    };
    let (signature, pq_signature) = sign_account(account, &statement, hybrid);
    Ok(ActivateDeviceRequest {
        account_envelope: wrap_account_for_device(account, recipient, user_id, device_id)?,
        signature,
        pq_signature,
    })
}

/// The account's signature over `statement`: Ed25519, and with `hybrid`
/// its ML-DSA half too (#79).
fn sign_account(
    account: &AccountSecret,
    statement: &[u8],
    hybrid: bool,
) -> (Vec<u8>, Option<Vec<u8>>) {
    if hybrid {
        let s = account.sign_hybrid(statement);
        (s.signature, Some(s.pq_signature))
    } else {
        (account.sign(statement).to_vec(), None)
    }
}

/// A device's own upgrade (#77, `PUT /devices/{id}/kem`): its KEM key (the
/// device must have one, generated and saved first), the account's approval
/// covering it (with `hybrid`, both halves: [`approve_device`]), and the
/// account secret sealed to it — opened again here before it's sent.
pub fn upgrade_device(
    account: &AccountSecret,
    user_id: &str,
    device_id: &str,
    device: &DeviceKey,
    hybrid: bool,
) -> Result<DeviceKemRequest> {
    let kem = device
        .kem_public()
        .ok_or_else(|| EngineError::Invalid("this device has no KEM key yet".into()))?;
    let req = approve_device(
        account,
        user_id,
        device_id,
        &device.public,
        Some(kem),
        hybrid,
    )?;
    check_approved_account(
        &device.unwrap_account(&req.account_envelope, user_id, device_id)?,
        &account.public(),
    )?;
    Ok(DeviceKemRequest {
        kem_public: kem.to_vec(),
        approval_signature: req.signature,
        account_envelope: req.account_envelope,
        pq_signature: req.pq_signature,
    })
}

/// The approval code for a device (see [`keys::device_verification_code`]):
/// over its KEM key too if it has one (`device_kem_public`, as registered).
/// `account` is the account key: on the approving device its own, on the new
/// device the published key it pinned, which an approved secret must then
/// match ([`check_approved_account`]).
pub fn verification_code(
    user_id: &str,
    device_id: &str,
    device_public: &[u8],
    device_kem_public: Option<&[u8]>,
    account: &AccountPublic,
) -> Option<String> {
    let pk: [u8; 32] = device_public.try_into().ok()?;
    Some(keys::device_verification_code(
        user_id,
        device_id,
        &pk,
        device_kem_public,
        account,
    ))
}

/// The account key a new device expects: the published one, checked.
pub fn published_account(user_id: &str, key: &PublicAccountKey) -> Result<AccountPublic> {
    if key.user_id != user_id {
        return Err(EngineError::Invalid(
            "the server returned an account key for a different user".into(),
        ));
    }
    Ok(key.verify()?)
}

/// Refuse an account secret that doesn't belong to the account key a device
/// was approved for: anyone (the server too) can encrypt a secret to a
/// device's public key.
pub fn check_approved_account(secret: &AccountSecret, expected: &AccountPublic) -> Result<()> {
    if secret.public() != *expected {
        return Err(EngineError::Invalid(
            "the keys sent to this device belong to a different account key than the one it was approved for"
                .into(),
        ));
    }
    Ok(())
}

/// New recovery key replacing the old one; `version` (the time in ms) must
/// be higher than that of the update it replaces. With `hybrid` (the server
/// has the account's post-quantum keys, #79), signed with both halves.
pub fn rotate_recovery(
    account: &AccountSecret,
    user_id: &str,
    version: u64,
    hybrid: bool,
) -> (RecoveryKey, RecoveryUpdate) {
    let rk = RecoveryKey::generate();
    let env = rk.wrap_account(account, user_id);
    let (signature, pq_signature) = sign_account(
        account,
        &keys::recovery_update_statement_v2(user_id, version, &env),
        hybrid,
    );
    (
        rk,
        RecoveryUpdate {
            recovery_envelope: env,
            signature,
            version: Some(version),
            pq_signature,
        },
    )
}

// ---------------------------------------------------------------- trust on first use

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinStatus {
    /// First time we see this user's key; it is now pinned.
    New,
    Match,
    /// The server presented a different key than the one pinned before.
    Changed,
}

/// Remember account-key fingerprints per user id; report changes.
pub fn check_pin(
    pins: &mut BTreeMap<String, String>,
    user_id: &str,
    fingerprint: &str,
) -> PinStatus {
    match pins.get(user_id) {
        None => {
            pins.insert(user_id.to_string(), fingerprint.to_string());
            PinStatus::New
        }
        Some(p) if p == fingerprint => PinStatus::Match,
        Some(_) => PinStatus::Changed,
    }
}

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

// ---------------------------------------------------------------- vault replica

/// A local update not yet acknowledged by the server.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    pub client_update_id: String,
    pub object_id: String,
    /// Plaintext CRDT update (re-encrypted with the current epoch on retry).
    pub update: Vec<u8>,
}

#[derive(Default, Debug, Clone)]
pub struct Applied {
    /// Objects whose content changed.
    pub objects: BTreeSet<String>,
    pub index_changed: bool,
    pub purged: BTreeSet<String>,
    /// Objects whose deletion for good was undone: fetch their changes
    /// again and apply them with [`VaultReplica::apply_restored`].
    pub restored: BTreeSet<String>,
    /// Notes whose comments changed.
    pub comments: BTreeSet<String>,
}

impl Applied {
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
            && !self.index_changed
            && self.purged.is_empty()
            && self.restored.is_empty()
            && self.comments.is_empty()
    }

    pub fn merge(&mut self, o: Applied) {
        self.objects.extend(o.objects);
        self.index_changed |= o.index_changed;
        self.purged.extend(o.purged);
        self.restored.extend(o.restored);
        self.comments.extend(o.comments);
    }
}

/// Updates since the last snapshot after which a client should compact.
pub const COMPACT_AFTER: u32 = 200;

/// Content received before we had the key to read it (e.g. a note just got
/// its own key, or the vault key was rotated, and the update arrived before
/// the new key). Kept and replayed by [`VaultReplica::retry_deferred`] once the
/// keys are refreshed, so nothing is skipped.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deferred {
    Update(Update),
    Snapshot(Snapshot),
}

const MAX_DEFERRED: usize = 20_000;

/// True if the error means "we don't hold this key yet" (refresh keys and retry).
pub fn missing_key(e: &EngineError) -> bool {
    matches!(e, EngineError::Crypto(CryptoError::MissingEpoch(_)))
}

/// Local replica of one vault: keys, index, notes and sync bookkeeping.
pub struct VaultReplica {
    pub id: String,
    pub role: Role,
    pub keyring: VaultKeyring,
    pub meta: VaultMeta,
    pub index: IndexDoc,
    pub notes: HashMap<String, NoteDoc>,
    /// Highest sequence number applied (see protocol §6).
    pub seq: i64,
    /// Highest `head_seq` ever reported by the server (rollback detection).
    pub max_head_seen: i64,
    pub since_snapshot: HashMap<String, u32>,
    pub pending: Vec<Pending>,
    /// Objects permanently deleted on the server.
    pub purged: BTreeSet<String>,
    /// Objects whose deletion for good was undone, by the sequence number
    /// of the undo, until their content is fetched again and applied
    /// ([`apply_restored`](Self::apply_restored)). Like [`dropped`](Self::dropped),
    /// `seq` never moves past them before: a catch-up after a reload or a
    /// lost connection delivers the undo again, and the fetch is retried.
    pub restoring: BTreeMap<i64, String>,
    /// Document keyrings of individually shared notes (object id → keys).
    /// Content of these notes is encrypted with their own key instead of the vault key.
    pub doc_keys: HashMap<String, VaultKeyring>,
    /// False when we only have access to individually shared notes of this
    /// vault, not to the vault itself.
    pub member: bool,
    /// Notes shared with someone individually (see [`shared_objects`]).
    /// Every note may have a document key; only these are shared.
    pub shared: BTreeSet<String>,
    /// For those: the first document key epoch the people they're shared
    /// with have (see [`share_from`]).
    pub share_from: HashMap<String, u32>,
    /// Comments on notes (note id → its records), from the notes' comments
    /// objects (`c_<note id>`, docs/comments.md).
    pub comments: HashMap<String, CommentLog>,
    /// Received items waiting for a key we don't have yet.
    pub deferred: Vec<Deferred>,
    /// Updates that could not even be deferred (queue full): sequence number
    /// and object. `seq` never moves past the first of them, so the next
    /// catch-up fetches them again instead of skipping them for good. (With
    /// the object: notes shared with us count in positions of their own,
    /// so two of a vault can have the same number.)
    pub dropped: BTreeSet<(i64, String)>,
    /// Who may author content here, from the vault's verified membership
    /// log (`None`: not checked, e.g. no log, or a recipient's replica).
    /// Set it with [`VaultReplica::set_authors`].
    pub authors: Option<memberlog::Authors>,
    /// Content whose author our copy of the log doesn't know (or knows with
    /// another key): perhaps the log moved on. Kept until the log is
    /// reloaded ([`VaultReplica::needs_log`]); updates also stay in
    /// `dropped`, so the cursor never passes them before that.
    pub unverified: Vec<Deferred>,
}

impl VaultReplica {
    pub fn new(id: &str, role: Role, keyring: VaultKeyring, meta: VaultMeta) -> Self {
        VaultReplica {
            id: id.to_string(),
            role,
            keyring,
            meta,
            index: IndexDoc::new(),
            notes: HashMap::new(),
            seq: 0,
            max_head_seen: 0,
            since_snapshot: HashMap::new(),
            pending: Vec::new(),
            purged: BTreeSet::new(),
            restoring: BTreeMap::new(),
            doc_keys: HashMap::new(),
            shared: BTreeSet::new(),
            share_from: HashMap::new(),
            member: true,
            comments: HashMap::new(),
            deferred: Vec::new(),
            dropped: BTreeSet::new(),
            authors: None,
            unverified: Vec::new(),
        }
    }

    /// Replica for someone who can only access individually shared notes.
    pub fn for_shared_notes(vault_id: &str) -> Self {
        let mut r = VaultReplica::new(
            vault_id,
            Role::Viewer,
            VaultKeyring::new(vault_id),
            VaultMeta::default(),
        );
        r.member = false;
        r
    }

    pub fn can_write(&self) -> bool {
        self.role.can_write()
    }

    /// Whether a note is shared with someone individually.
    pub fn is_shared_object(&self, object_id: &str) -> bool {
        self.shared.contains(object_id)
    }

    /// Keyring used to encrypt new content of an object. A note's comments
    /// use the note's key.
    pub fn ring_for(&self, object_id: &str) -> &VaultKeyring {
        let keyed = comments_note(object_id).unwrap_or(object_id);
        self.doc_keys.get(keyed).unwrap_or(&self.keyring)
    }

    /// What an object is to the server: a drawing if its index entry says
    /// so, else a note (the index and comments too). Sent with what creates
    /// the object ([`ObjectKeyUpdate::kind`], [`PushUpdate::kind`]).
    pub fn object_kind(&self, object_id: &str) -> ObjectKind {
        match self.index.get(object_id) {
            Some(e) if e.kind == crate::doc::EntryKind::Drawing => ObjectKind::Drawing,
            _ => ObjectKind::Note,
        }
    }

    /// Encrypt content of an object with the right key (document key if shared).
    pub fn encrypt_object(
        &self,
        purpose: Purpose,
        object_id: &str,
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        Ok(self
            .ring_for(object_id)
            .encrypt(purpose, object_id, plaintext)?)
    }

    /// Decrypt content of an object; the header epoch selects vault or document key.
    pub fn decrypt_object(
        &self,
        purpose: Purpose,
        object_id: &str,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>> {
        let epoch = crate::crypto::sym_epoch(ciphertext)?;
        let ring = if keys::is_doc_epoch(epoch) {
            self.doc_keys
                .get(comments_note(object_id).unwrap_or(object_id))
                .ok_or(CryptoError::MissingEpoch(epoch))?
        } else {
            &self.keyring
        };
        Ok(ring.decrypt(purpose, object_id, ciphertext)?)
    }

    fn apply_plain(
        &mut self,
        object_id: &str,
        plain: &[u8],
        seq: i64,
        epoch: u32,
    ) -> Result<Applied> {
        let mut a = Applied::default();
        if let Some(note) = comments_note(object_id) {
            return self.apply_comment(note, plain, Some(seq), epoch);
        }
        if object_id == INDEX_OBJECT_ID {
            self.index.apply_update(plain)?;
            a.index_changed = true;
        } else {
            if self.purged.contains(object_id) {
                return Ok(a);
            }
            self.notes
                .entry(object_id.to_string())
                .or_default()
                .apply_update(plain)?;
            a.objects.insert(object_id.to_string());
        }
        Ok(a)
    }

    /// Keep content we can't decrypt yet; false if there is no room.
    fn defer(&mut self, d: Deferred) -> bool {
        if self.deferred.len() < MAX_DEFERRED {
            self.deferred.push(d);
            true
        } else {
            false
        }
    }

    /// Move the sequence cursor forward, but never past an update that was
    /// dropped because it couldn't be kept (see [`VaultReplica::dropped`]),
    /// or an undone deletion whose content isn't back yet
    /// ([`VaultReplica::restoring`]).
    fn advance(&mut self, seq: i64) {
        self.seq = self.seq.max(seq);
        let first = [
            self.dropped.first().map(|(seq, _)| seq),
            self.restoring.keys().next(),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(&first) = first {
            self.seq = self.seq.min(first - 1);
        }
    }

    /// Whether everything of this object that arrived is applied: none of
    /// it waits for a key or for the membership log.
    pub fn is_complete(&self, object_id: &str) -> bool {
        !self.object_incomplete(object_id)
            && !self.unverified.iter().any(|d| match d {
                Deferred::Update(u) => u.object_id == object_id,
                Deferred::Snapshot(s) => s.object_id == object_id,
            })
    }

    /// Whether some content of this object is still waiting for a key; its
    /// local state then lacks changes that `seq` already counts.
    fn object_incomplete(&self, object_id: &str) -> bool {
        self.dropped.iter().any(|(_, o)| o == object_id)
            || self.restoring.values().any(|o| o == object_id)
            || self.deferred.iter().any(|d| match d {
                Deferred::Update(u) => u.object_id == object_id,
                Deferred::Snapshot(s) => s.object_id == object_id,
            })
    }

    pub fn apply_snapshot(&mut self, s: &Snapshot) -> Result<Applied> {
        self.apply_snapshot_checked(s, false)
    }

    fn apply_snapshot_checked(&mut self, s: &Snapshot, recheck: bool) -> Result<Applied> {
        if let Some(a) = &self.authors
            && let Err(e) = a.check_snapshot(
                &s.object_id,
                s.covers_seq,
                &s.author_id,
                &s.payload,
                s.signature.as_deref(),
            )
        {
            if !recheck && e.may_be_outdated() && self.unverified.len() < MAX_DEFERRED {
                self.unverified.push(Deferred::Snapshot(s.clone()));
            }
            return Err(e.into());
        }
        let plain = match self.decrypt_object(Purpose::Snapshot, &s.object_id, &s.payload) {
            Ok(p) => p,
            Err(e) => {
                if missing_key(&e) {
                    self.defer(Deferred::Snapshot(s.clone()));
                }
                return Err(e);
            }
        };
        if comments_note(&s.object_id).is_some() {
            return Err(EngineError::Invalid("comments have no snapshots".into()));
        }
        let a = self.apply_plain(&s.object_id, &plain, s.covers_seq, 0)?;
        self.since_snapshot.insert(s.object_id.clone(), 0);
        Ok(a)
    }

    /// Apply a server update. Always applied (CRDT merges are idempotent), so
    /// out-of-order delivery can never drop content. Updates we cannot read
    /// yet are deferred (see [`Deferred`]).
    pub fn apply_update(&mut self, u: &Update) -> Result<Applied> {
        self.apply_update_checked(u, false)
    }

    fn apply_update_checked(&mut self, u: &Update, recheck: bool) -> Result<Applied> {
        if let Some(a) = &self.authors
            && let Err(e) = a.check_update(
                &u.object_id,
                u.seq,
                &u.author_id,
                &u.payload,
                u.signature.as_deref(),
            )
        {
            if !recheck && e.may_be_outdated() && self.unverified.len() < MAX_DEFERRED {
                // Until the log is reloaded: the cursor stops before it.
                self.unverified.push(Deferred::Update(u.clone()));
                self.dropped.insert((u.seq, u.object_id.clone()));
            } else {
                // Refused for good (unsigned, or checked against a fresh log).
                self.dropped.remove(&(u.seq, u.object_id.clone()));
            }
            self.advance(u.seq);
            return Err(e.into());
        }
        let plain = match self.decrypt_object(Purpose::Update, &u.object_id, &u.payload) {
            Ok(p) => p,
            Err(e) => {
                if missing_key(&e) && !self.defer(Deferred::Update(u.clone())) {
                    self.dropped.insert((u.seq, u.object_id.clone()));
                }
                self.advance(u.seq);
                return Err(e);
            }
        };
        self.dropped.remove(&(u.seq, u.object_id.clone()));
        self.advance(u.seq);
        let epoch = crate::crypto::sym_epoch(&u.payload).unwrap_or(0);
        let a = self.apply_plain(&u.object_id, &plain, u.seq, epoch)?;
        if comments_note(&u.object_id).is_none() {
            *self.since_snapshot.entry(u.object_id.clone()).or_default() += 1;
        }
        Ok(a)
    }

    /// Whether some received content waits for a fresh copy of the vault's
    /// membership log (reload it, then call [`set_authors`](Self::set_authors)).
    pub fn needs_log(&self) -> bool {
        !self.unverified.is_empty()
    }

    /// Use who may author content from a (re)loaded log, and check the
    /// content that waited for it once more; what fails now is refused.
    pub fn set_authors(
        &mut self,
        authors: Option<memberlog::Authors>,
    ) -> (Applied, Vec<EngineError>) {
        self.authors = authors;
        let mut all = Applied::default();
        let mut errors = Vec::new();
        for d in std::mem::take(&mut self.unverified) {
            let r = match &d {
                Deferred::Snapshot(s) => self.apply_snapshot_checked(s, true),
                Deferred::Update(u) => self.apply_update_checked(u, true),
            };
            match r {
                Ok(a) => all.merge(a),
                Err(e) => errors.push(e),
            }
        }
        (all, errors)
    }

    /// Whether some received content is waiting for keys (refresh them, then
    /// call [`retry_deferred`](Self::retry_deferred)).
    pub fn needs_keys(&self) -> bool {
        !self.deferred.is_empty()
    }

    /// Replay deferred content after keys were refreshed.
    pub fn retry_deferred(&mut self) -> (Applied, Vec<EngineError>) {
        let mut all = Applied::default();
        let mut errors = Vec::new();
        for d in std::mem::take(&mut self.deferred) {
            let r = match &d {
                Deferred::Snapshot(s) => self.apply_snapshot(s),
                Deferred::Update(u) => self.apply_update(u),
            };
            match r {
                Ok(a) => all.merge(a),
                Err(e) => errors.push(e),
            }
        }
        (all, errors)
    }

    pub fn apply_purge(&mut self, object_id: &str, seq: i64) -> Applied {
        // A note's comments go with it.
        self.comments
            .remove(comments_note(object_id).unwrap_or(object_id));
        self.notes.remove(object_id);
        self.since_snapshot.remove(object_id);
        self.pending.retain(|p| p.object_id != object_id);
        self.purged.insert(object_id.to_string());
        self.dropped.retain(|(_, o)| o != object_id);
        self.restoring.retain(|_, o| o != object_id);
        self.advance(seq);
        let mut a = Applied::default();
        a.purged.insert(object_id.to_string());
        a
    }

    /// Deleting an object for good was undone (at `seq`): it is back, but
    /// its content has to be fetched again — this replica dropped it, or
    /// (a stored copy reloaded, say) may not have it all. Until
    /// [`apply_restored`](Self::apply_restored) and
    /// [`restored`](Self::restored), the object counts as incomplete and
    /// `seq` stays before the undo.
    pub fn apply_restore(&mut self, object_id: &str, seq: i64) -> Applied {
        self.purged.remove(object_id);
        self.restoring.insert(seq, object_id.to_string());
        self.advance(seq);
        let mut a = Applied::default();
        a.restored.insert(object_id.to_string());
        a
    }

    /// Apply one page of a restored object's changes, fetched from the
    /// start (`GET …/objects/{o}/changes?since=0`; it holds the note's
    /// comments too). Anything else in the page is left alone, and the
    /// cursor doesn't move past what the vault's own stream delivered.
    pub fn apply_restored(
        &mut self,
        object_id: &str,
        page: &ChangesResponse,
    ) -> (Applied, Vec<EngineError>) {
        let mut all = Applied::default();
        let mut errors = Vec::new();
        let ours = |o: &str| comments_note(o).unwrap_or(o) == object_id;
        let waiting = |r: &Self| r.deferred.len() + r.unverified.len();
        for s in page.snapshots.iter().filter(|s| ours(&s.object_id)) {
            let before = waiting(self);
            match self.apply_snapshot(s) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        for u in page.updates.iter().filter(|u| ours(&u.object_id)) {
            let before = waiting(self);
            match self.apply_update(u) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        (all, errors)
    }

    /// Every page of a restored object's changes was applied (or it is gone
    /// again, `404`): the cursor may move past its undo.
    pub fn restored(&mut self, object_id: &str) {
        let last = self
            .restoring
            .iter()
            .filter(|(_, o)| *o == object_id)
            .map(|(s, _)| *s)
            .max();
        self.restoring.retain(|_, o| o != object_id);
        if let Some(s) = last {
            self.advance(s);
        }
    }

    /// Apply one catch-up page. Decryption failures of individual items are
    /// collected rather than aborting, so one bad ciphertext cannot hide the rest.
    /// Items that only wait for a key or a fresh membership log aren't errors:
    /// they are kept and replayed ([`Deferred`], [`VaultReplica::needs_keys`]).
    pub fn apply_changes(&mut self, ch: &ChangesResponse) -> (Applied, Vec<EngineError>) {
        let mut all = Applied::default();
        let mut errors = Vec::new();
        let waiting = |r: &Self| r.deferred.len() + r.unverified.len();
        for s in &ch.snapshots {
            let before = waiting(self);
            match self.apply_snapshot(s) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        for u in &ch.updates {
            let before = waiting(self);
            match self.apply_update(u) {
                Ok(a) => all.merge(a),
                Err(_) if waiting(self) > before => {}
                Err(e) => errors.push(e),
            }
        }
        // Deleted for good and undone, in the order they happened.
        let mut gone: Vec<(i64, &str, bool)> = ch
            .purged
            .iter()
            .map(|p| (p.seq, p.object_id.as_str(), false))
            .chain(
                ch.restored
                    .iter()
                    .map(|r| (r.seq, r.object_id.as_str(), true)),
            )
            .collect();
        gone.sort();
        for (seq, object_id, back) in gone {
            all.merge(if back {
                self.apply_restore(object_id, seq)
            } else {
                self.apply_purge(object_id, seq)
            });
        }
        self.advance(ch.next_since.min(ch.head_seq));
        self.observe_head(ch.head_seq);
        (all, errors)
    }

    /// Record the server's head; returns true if it went backwards (possible
    /// rollback or restore from backup).
    pub fn observe_head(&mut self, head: i64) -> bool {
        let rolled_back = head < self.max_head_seen;
        self.max_head_seen = self.max_head_seen.max(head);
        rolled_back
    }

    /// The server delivered everything up to `head` (WebSocket `synced`).
    pub fn synced(&mut self, head: i64) -> bool {
        let rb = self.observe_head(head);
        self.advance(head);
        rb
    }

    /// Record and encrypt a local change for sending.
    pub fn local_change(&mut self, object_id: &str, update: Vec<u8>) -> Result<PushUpdate> {
        let client_update_id = random_id();
        let payload = self.encrypt_object(Purpose::Update, object_id, &update)?;
        self.pending.push(Pending {
            client_update_id: client_update_id.clone(),
            object_id: object_id.to_string(),
            update,
        });
        Ok(PushUpdate {
            object_id: object_id.to_string(),
            client_update_id,
            payload,
            signature: None,
            kind: self.object_kind(object_id),
        })
    }

    /// All unacknowledged updates, encrypted with the current epoch.
    pub fn pending_pushes(&self) -> Result<Vec<PushUpdate>> {
        self.pending
            .iter()
            .map(|p| {
                Ok(PushUpdate {
                    object_id: p.object_id.clone(),
                    client_update_id: p.client_update_id.clone(),
                    payload: self.encrypt_object(Purpose::Update, &p.object_id, &p.update)?,
                    signature: None,
                    kind: self.object_kind(&p.object_id),
                })
            })
            .collect()
    }

    /// Mark pushed updates as stored. `in_order` is true for WebSocket acks,
    /// which arrive in log order and so also advance `seq`; REST responses can
    /// overtake other clients' updates still in flight and must not.
    pub fn ack(&mut self, results: &[PushResult], in_order: bool) {
        for r in results {
            if let Some(i) = self
                .pending
                .iter()
                .position(|p| p.client_update_id == r.client_update_id)
            {
                let p = self.pending.remove(i);
                if let Some(note) = comments_note(&p.object_id) {
                    // Stored (under the key it was just sent with): it
                    // gets its place in the log.
                    let epoch = self.ring_for(&p.object_id).current_epoch().unwrap_or(0);
                    let _ = self.apply_comment(note, &p.update, Some(r.seq), epoch);
                } else {
                    *self.since_snapshot.entry(p.object_id).or_default() += 1;
                }
            }
            if in_order {
                self.advance(r.seq);
            }
        }
    }

    /// Objects that have accumulated enough updates to be worth compacting.
    /// Only vault members compact: their stream covers every object, so `seq`
    /// is a valid `covers_seq` for any of them.
    pub fn compaction_candidates(&self) -> Vec<String> {
        if !self.can_write() || !self.member {
            return vec![];
        }
        self.since_snapshot
            .iter()
            .filter(|(o, n)| {
                **n >= COMPACT_AFTER
                    && !self.pending.iter().any(|p| &p.object_id == *o)
                    && !self.object_incomplete(o)
            })
            .map(|(o, _)| o.clone())
            .collect()
    }

    /// Encrypted snapshot of an object's full state covering `self.seq`.
    /// Refused while some of the object's content waits for a key: the
    /// snapshot would claim to cover changes it doesn't contain, and the
    /// server would then drop them.
    pub fn snapshot_request(&self, object_id: &str) -> Result<CreateSnapshotRequest> {
        if comments_note(object_id).is_some() {
            return Err(EngineError::Invalid("comments have no snapshots".into()));
        }
        if self.object_incomplete(object_id) {
            return Err(EngineError::Invalid(
                "some changes of this note are still waiting for a key".into(),
            ));
        }
        let state = if object_id == INDEX_OBJECT_ID {
            self.index.encode_state()
        } else {
            self.notes
                .get(object_id)
                .ok_or_else(|| EngineError::Invalid("unknown object".into()))?
                .encode_state()
        };
        Ok(CreateSnapshotRequest {
            snapshot_id: random_id(),
            covers_seq: self.seq,
            payload: self.encrypt_object(Purpose::Snapshot, object_id, &state)?,
            signature: None,
            carries: false,
        })
    }

    pub fn snapshot_created(&mut self, object_id: &str) {
        self.since_snapshot.insert(object_id.to_string(), 0);
    }

    pub fn note(&self, id: &str) -> Option<&NoteDoc> {
        self.notes.get(id)
    }

    /// Add a received or stored comment record (the plaintext of an update
    /// of the note's comments object), encrypted with key `epoch`.
    fn apply_comment(
        &mut self,
        note_id: &str,
        plain: &[u8],
        seq: Option<i64>,
        epoch: u32,
    ) -> Result<Applied> {
        let mut a = Applied::default();
        if self.purged.contains(note_id) || self.purged.contains(&comments_object(note_id)) {
            return Ok(a);
        }
        let signed = Signed::from_payload(plain)?;
        if self
            .comments
            .entry(note_id.to_string())
            .or_default()
            .insert(signed, seq, epoch)?
        {
            a.comments.insert(note_id.to_string());
        }
        Ok(a)
    }

    /// A note's comments as kept in a local copy (`None`: it has none).
    pub fn comments_state(&self, note_id: &str) -> Option<Vec<u8>> {
        self.comments
            .get(note_id)
            .filter(|l| !l.is_empty())
            .map(CommentLog::to_bytes)
    }

    /// Restore a note's comments kept with [`VaultReplica::comments_state`].
    pub fn restore_comments(&mut self, note_id: &str, state: &[u8]) -> Result<()> {
        self.comments
            .insert(note_id.to_string(), CommentLog::from_bytes(state)?);
        Ok(())
    }

    /// Show a queued (not acknowledged) comment record of a local copy again.
    pub fn restore_pending_comment(&mut self, p: &Pending) -> Result<()> {
        let note = comments_note(&p.object_id)
            .ok_or_else(|| EngineError::Invalid("not a comment".into()))?
            .to_string();
        self.apply_comment(&note, &p.update, None, 0).map(|_| ())
    }

    /// Send a comment record (signed by its author, [`Signed::sign`]) on
    /// note `note_id`; it shows at once, marked as not stored yet.
    pub fn local_comment(&mut self, note_id: &str, signed: &Signed) -> Result<PushUpdate> {
        let payload = signed.to_payload();
        self.comments
            .entry(note_id.to_string())
            .or_default()
            .insert(signed.clone(), None, 0)?;
        self.local_change(&comments_object(note_id), payload)
    }

    /// Whether people note `note_id` is shared with can read content under
    /// key `epoch` (the note's own keys from where sharing started).
    fn readable_by_recipients(&self, note_id: &str, epoch: u32) -> bool {
        self.share_from
            .get(note_id)
            .is_some_and(|from| keys::is_doc_epoch(epoch) && epoch >= *from)
    }

    /// When a note is shared with its existing comments: send again, under
    /// the note's own key, the comments people it's shared with can't read
    /// yet. Their authors' signatures still hold (they cover the content).
    pub fn carry_comments(&mut self, note_id: &str) -> Result<Vec<PushUpdate>> {
        if !self.shared.contains(note_id) || !self.share_from.contains_key(note_id) {
            return Err(EngineError::Invalid(
                "the note isn't shared (as far as the keys we have say)".into(),
            ));
        }
        let payloads: Vec<Vec<u8>> = self
            .comments
            .get(note_id)
            .map(|log| {
                log.entries()
                    .iter()
                    .filter(|e| e.seq.is_some() && !self.readable_by_recipients(note_id, e.epoch))
                    .map(|e| e.signed.to_payload())
                    .collect()
            })
            .unwrap_or_default();
        let object = comments_object(note_id);
        payloads
            .into_iter()
            .map(|p| self.local_change(&object, p))
            .collect()
    }

    /// Every stored comment record to send again after the server lost
    /// some (a rollback), as `(object, plaintext)`. For shared notes only
    /// what people they're shared with can read already: the rest stays the
    /// members' (and the server refuses it under older keys).
    pub fn comments_to_resend(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for (note, log) in &self.comments {
            let shared = self.shared.contains(note);
            for e in log.entries().iter().filter(|e| e.seq.is_some()) {
                if !shared || self.readable_by_recipients(note, e.epoch) {
                    out.push((comments_object(note), e.signed.to_payload()));
                }
            }
        }
        out
    }

    /// A note's comment threads (see [`comments::threads`]). `known_key`
    /// gives authors' keys beyond the vault's membership log (e.g. pinned
    /// ones, for people a note is shared with); `is_owner` whether a user
    /// owns the vault.
    pub fn comment_threads(
        &self,
        note_id: &str,
        known_key: impl Fn(&str) -> Option<AccountPublic>,
        is_owner: impl Fn(&str) -> bool,
    ) -> Vec<comments::Thread> {
        let Some(log) = self.comments.get(note_id) else {
            return Vec::new();
        };
        comments::threads(
            log,
            |e| {
                let author = &e.record.author;
                let mut keys: Vec<AccountPublic> = self
                    .authors
                    .as_ref()
                    .map(|a| {
                        a.comment_keys(note_id, author)
                            .into_iter()
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                keys.extend(known_key(author));
                if keys.is_empty() {
                    return Some(comments::Trust::Unknown);
                }
                keys.iter()
                    .any(|k| e.signed.verify(k, &self.id, note_id))
                    .then_some(comments::Trust::Verified)
            },
            is_owner,
        )
    }

    /// What search sees of a note or drawing: a note's text, the texts in a
    /// drawing.
    pub fn searchable_text(&self, id: &str) -> String {
        let is_drawing = self
            .index
            .get(id)
            .is_some_and(|e| e.kind == crate::doc::EntryKind::Drawing);
        match self.notes.get(id) {
            Some(d) if is_drawing => d.drawing().text(),
            _ => self.note_text(id),
        }
    }

    pub fn note_text(&self, id: &str) -> String {
        self.notes.get(id).map(|n| n.text()).unwrap_or_default()
    }

    /// Decrypt a historical snapshot into note text.
    pub fn decrypt_revision(&self, s: &Snapshot) -> Result<String> {
        let plain = self.decrypt_object(Purpose::Snapshot, &s.object_id, &s.payload)?;
        Ok(NoteDoc::from_updates([plain.as_slice()])?.text())
    }

    /// A drawing as a stored version (snapshot) has it.
    pub fn decrypt_drawing_revision(&self, s: &Snapshot) -> Result<notekpr_draw::scene::Scene> {
        let plain = self.decrypt_object(Purpose::Snapshot, &s.object_id, &s.payload)?;
        Ok(NoteDoc::from_updates([plain.as_slice()])?.drawing().scene())
    }

    pub fn encrypt_attachment(&self, attachment_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        Ok(self
            .keyring
            .encrypt(Purpose::Attachment, attachment_id, data)?)
    }

    pub fn decrypt_attachment(&self, attachment_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        Ok(self
            .keyring
            .decrypt(Purpose::Attachment, attachment_id, data)?)
    }

    pub fn encrypt_awareness(&self, object_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        self.encrypt_object(Purpose::Awareness, object_id, data)
    }

    pub fn decrypt_awareness(&self, object_id: &str, data: &[u8]) -> Result<Vec<u8>> {
        self.decrypt_object(Purpose::Awareness, object_id, data)
    }
}

/// Plaintext presence record, encrypted with purpose `Awareness`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Presence {
    pub name: String,
    pub color: String,
    /// Note being viewed, if any.
    pub object_id: Option<String>,
    /// Cursor as (anchor, head) UTF-8 byte offsets.
    pub cursor: Option<(usize, usize)>,
    pub at: i64,
    /// On a drawing: where the pointer is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<DrawingPointer>,
    /// On a drawing: the elements selected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
}

/// Someone's pointer on a drawing, in the drawing's coordinates.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct DrawingPointer {
    pub x: f64,
    pub y: f64,
    /// They point with the laser…
    #[serde(default)]
    pub laser: bool,
    /// …held down (it draws a trail).
    #[serde(default)]
    pub down: bool,
}

#[cfg(test)]
mod tests;
