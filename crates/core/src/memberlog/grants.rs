#[cfg(doc)]
use super::key_commitment;
use crate::crypto;
use crate::keys::{self, AccountPublic, AccountSecret, VaultKey};

// ---------------------------------------------------------------- note key grants

const GRANT_DOMAIN: &str = "notekpr/v1/sig/note-key";
const NOTE_COMMIT_CONTEXT: &str = "notekpr v1 note key commitment";

/// Commitment to a note's document key (as [`key_commitment`] for vault keys).
pub fn note_key_commitment(vault_id: &str, object_id: &str, epoch: u32, key: &VaultKey) -> Vec<u8> {
    let m = crypto::statement(
        "note-key",
        &[
            vault_id.as_bytes(),
            object_id.as_bytes(),
            &epoch.to_be_bytes(),
            &key.0,
        ],
    );
    crypto::kdf_hash(NOTE_COMMIT_CONTEXT, &m).to_vec()
}

fn grant_statement(
    vault_id: &str,
    object_id: &str,
    user_id: &str,
    epoch: u32,
    commit: &[u8],
) -> Vec<u8> {
    crypto::statement(
        GRANT_DOMAIN,
        &[
            vault_id.as_bytes(),
            object_id.as_bytes(),
            user_id.as_bytes(),
            &epoch.to_be_bytes(),
            commit,
        ],
    )
}

/// The owner's signature on giving `user_id` a note's key at `epoch`: the
/// person it is shared with checks it, so a server can't hand them a key of
/// its own (and then read what they write).
pub fn sign_note_grant(
    owner: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    user_id: &str,
    epoch: u32,
    key: &VaultKey,
) -> Vec<u8> {
    let commit = note_key_commitment(vault_id, object_id, epoch, key);
    owner
        .sign(&grant_statement(
            vault_id, object_id, user_id, epoch, &commit,
        ))
        .to_vec()
}

/// [`sign_note_grant`] with both halves (#79): for an owner whose
/// post-quantum keys the log has, or will.
pub fn sign_note_grant_hybrid(
    owner: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    user_id: &str,
    epoch: u32,
    key: &VaultKey,
) -> keys::HybridSignature {
    let commit = note_key_commitment(vault_id, object_id, epoch, key);
    owner.sign_hybrid(&grant_statement(
        vault_id, object_id, user_id, epoch, &commit,
    ))
}

/// Check a grant with the owner's account key and, where the owner proof
/// gives it, their ML-DSA key (`ml_dsa`): then both halves are required
/// (#79, `keys::verify_hybrid`).
#[allow(clippy::too_many_arguments)]
pub fn verify_note_grant(
    owner: &AccountPublic,
    ml_dsa: Option<&[u8]>,
    vault_id: &str,
    object_id: &str,
    user_id: &str,
    epoch: u32,
    key: &VaultKey,
    signature: &[u8],
    pq_signature: Option<&[u8]>,
) -> bool {
    let commit = note_key_commitment(vault_id, object_id, epoch, key);
    keys::verify_hybrid(
        owner,
        ml_dsa,
        &grant_statement(vault_id, object_id, user_id, epoch, &commit),
        signature,
        pq_signature,
    )
    .is_ok()
}
