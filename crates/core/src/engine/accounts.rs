use std::collections::BTreeMap;

use super::{EngineError, Result};
use crate::keys::{
    self, AccountPublic, AccountSecret, DeviceKey, Recipient, RecoveryKey, wrap_account_for_device,
};
use crate::protocol::*;
use crate::random_id;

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
