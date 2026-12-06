//! The vault membership log (R3).
//!
//! The owners sign every membership and key change of a vault into a
//! hash-chained log that every client verifies. The server stores the log and
//! enforces it, but cannot write it: it can neither add a member no owner
//! added (owners' clients give vault keys only to members in the verified
//! log) nor hand out a vault key no owner made (each epoch's key is committed
//! to in the log, and members check the key they receive).
//!
//! Entry `n` carries the hash of entry `n - 1`; the first entry (`Create`, or
//! `Checkpoint` for a vault that existed before the log) has `seq = 0` and an
//! all-zero `prev`. Every entry is signed by someone who is an owner at that
//! point, except `Leave`, which the leaving member signs. A vault starts with
//! one owner, its creator; `MakeOwner` makes a member another one, and owners
//! are equal from then on: any of them may remove or demote another, as long
//! as one stays. The creator's key is the trust anchor, also once they have
//! gone: clients verify against the key they pinned for the creator (or their
//! own), as [`creator`] names them.
//!
//! The signed bytes are a length-prefixed encoding (`crypto::statement`), not
//! JSON, so they never depend on a serializer.
//!
//! **Post-quantum keys (#79).** A member may carry their post-quantum keys
//! ([`LogMember::pq`]), and `PqKeys` writes down those of someone the log
//! already has. Once the log has someone's keys, what they sign in it needs
//! both halves of a hybrid signature (Ed25519 and ML-DSA-87,
//! [`LogEntry::pq_signature`]); before that, Ed25519 alone, as always. So
//! once every owner of a vault has keys in its log, nobody can continue it
//! by forging Ed25519. The rules, applied to every entry:
//!
//! 1. once the log has the signer's keys, both halves are required;
//! 2. an entry that gives its own signer's keys (`Create`, a `PqKeys` of the
//!    signer) is checked with the key it gives;
//! 3. keys never change, nor go: someone listed again with the same account
//!    keys has the same post-quantum keys, and once the log had keys for
//!    someone, every listing of them with account keys carries some;
//! 4. an owner with keys makes owners only of members with keys;
//! 5. a second half from a signer without keys in the log is refused
//!    (rule 2 aside).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::b64;
use crate::crypto::{self, CryptoError, Key32};
use crate::keys::{self, AccountPq, AccountPublic, AccountSecret, VaultKey};
use crate::protocol::Role;

const SIG_DOMAIN: &str = "notekpr/v1/sig/member-log";
const HASH_CONTEXT: &str = "notekpr v1 member-log entry";
const COMMIT_CONTEXT: &str = "notekpr v1 vault key commitment";

/// A member as the owner vouches for them: their account keys are pinned
/// here, so a server can't swap them. Both keys are empty for someone added
/// before they set up encryption ("pending keys"); a `Rekey` entry pins
/// their keys once they have them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LogMember {
    pub user_id: String,
    pub role: Role,
    #[serde(with = "b64")]
    pub enc_public: Vec<u8>,
    #[serde(with = "b64")]
    pub sign_public: Vec<u8>,
    /// Their post-quantum keys (#79), once the log has them: from then on
    /// what they sign in it needs both halves, and keys are sealed to their
    /// KEM key. Only with account keys. Absent: none in the log (yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq: Option<AccountPq>,
}

impl LogMember {
    pub fn new(user_id: &str, role: Role, public: &AccountPublic) -> LogMember {
        LogMember {
            user_id: user_id.to_string(),
            role,
            enc_public: public.enc_public.to_vec(),
            sign_public: public.sign_public.to_vec(),
            pq: None,
        }
    }

    /// Someone without account keys yet.
    pub fn pending(user_id: &str, role: Role) -> LogMember {
        LogMember {
            user_id: user_id.to_string(),
            role,
            enc_public: vec![],
            sign_public: vec![],
            pq: None,
        }
    }

    /// The same listing with these post-quantum keys.
    pub fn with_pq(mut self, pq: Option<AccountPq>) -> LogMember {
        self.pq = pq;
        self
    }

    /// The pinned account keys (`None`: none yet).
    pub fn public(&self) -> Result<Option<AccountPublic>, LogError> {
        if self.enc_public.is_empty() && self.sign_public.is_empty() {
            return Ok(None);
        }
        Ok(Some(AccountPublic {
            enc_public: key32(&self.enc_public)?,
            sign_public: key32(&self.sign_public)?,
        }))
    }

    fn keys(&self, seq: u64) -> Result<AccountPublic, LogError> {
        self.public()?
            .ok_or(LogError::Invalid(seq, "no account keys"))
    }

    /// Four parts, and four more for post-quantum keys: a listing without
    /// them is signed exactly as before #79.
    fn encode(&self, out: &mut Vec<Vec<u8>>) {
        out.push(self.user_id.as_bytes().to_vec());
        out.push(role_tag(&self.role).to_vec());
        out.push(self.enc_public.clone());
        out.push(self.sign_public.clone());
        if let Some(pq) = &self.pq {
            out.push(b"pq".to_vec());
            out.push(pq.kem_suite.to_be_bytes().to_vec());
            out.push(pq.kem_public.clone());
            out.push(pq.ml_dsa_public.clone());
        }
    }

    /// Whether this lists `other`'s person with the same role and account
    /// keys (post-quantum keys aside).
    fn same_as(&self, other: &LogMember) -> bool {
        self.user_id == other.user_id && self.role == other.role && self.same_keys(other)
    }

    fn same_keys(&self, other: &LogMember) -> bool {
        self.enc_public == other.enc_public && self.sign_public == other.sign_public
    }
}

/// What one entry changes.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogBody {
    /// The vault was created by `owner`; `key_commit` commits to epoch 1.
    Create {
        owner: LogMember,
        #[serde(with = "b64")]
        key_commit: Vec<u8>,
    },
    /// The log starts for a vault that existed before it: the members as the
    /// owner's client saw them, trusted from here on, and the current epoch.
    Checkpoint {
        members: Vec<LogMember>,
        epoch: u32,
        #[serde(with = "b64")]
        key_commit: Vec<u8>,
    },
    Add {
        member: LogMember,
    },
    Role {
        user_id: String,
        role: Role,
    },
    /// A member's account key changed and an owner accepted the new one
    /// (another owner's, for an owner).
    Rekey {
        member: LogMember,
    },
    /// A member becomes an owner, equal to the others.
    MakeOwner {
        user_id: String,
    },
    Remove {
        user_id: String,
    },
    /// A member left the vault (signed by them).
    Leave {
        user_id: String,
    },
    /// The vault key moved to `epoch`.
    Rotate {
        epoch: u32,
        #[serde(with = "b64")]
        key_commit: Vec<u8>,
    },
    /// A note is shared with someone who is not a member (their key pinned),
    /// or their role on it changes.
    Share {
        object_id: String,
        member: LogMember,
    },
    /// A note is no longer shared with someone.
    Unshare {
        object_id: String,
        user_id: String,
    },
    /// From the log's sequence number `from_seq` on (updates with a higher
    /// one, snapshots covering more), content must be signed by its author.
    /// `0`: all of it, whatever position the server gives it (a vault signed
    /// from its start, where no content can be from before).
    RequireSigned {
        from_seq: i64,
    },
    /// An owner writes down the post-quantum keys of someone the log already
    /// has (#79): listed as the log has them (role, account keys), now with
    /// `pq`. One person an entry, so that one can be shown to people a
    /// single note is shared with without the vault's other members.
    PqKeys {
        member: LogMember,
    },
    /// A kind of entry from a newer release. It can't be checked (what is
    /// signed depends on fields this release doesn't know), so the log can't
    /// be verified from here on: apps say to update ([`LogError::Newer`]).
    /// Servers refuse it.
    #[serde(other)]
    Unknown,
}

impl LogBody {
    fn encode(&self) -> Vec<u8> {
        let mut parts: Vec<Vec<u8>> = Vec::new();
        match self {
            LogBody::Create { owner, key_commit } => {
                parts.push(b"create".to_vec());
                owner.encode(&mut parts);
                parts.push(key_commit.clone());
            }
            LogBody::Checkpoint {
                members,
                epoch,
                key_commit,
            } => {
                parts.push(b"checkpoint".to_vec());
                parts.push((members.len() as u32).to_be_bytes().to_vec());
                for m in members {
                    m.encode(&mut parts);
                }
                parts.push(epoch.to_be_bytes().to_vec());
                parts.push(key_commit.clone());
            }
            LogBody::Add { member } => {
                parts.push(b"add".to_vec());
                member.encode(&mut parts);
            }
            LogBody::Role { user_id, role } => {
                parts.push(b"role".to_vec());
                parts.push(user_id.as_bytes().to_vec());
                parts.push(role_tag(role).to_vec());
            }
            LogBody::Rekey { member } => {
                parts.push(b"rekey".to_vec());
                member.encode(&mut parts);
            }
            LogBody::MakeOwner { user_id } => {
                parts.push(b"make-owner".to_vec());
                parts.push(user_id.as_bytes().to_vec());
            }
            LogBody::Remove { user_id } => {
                parts.push(b"remove".to_vec());
                parts.push(user_id.as_bytes().to_vec());
            }
            LogBody::Leave { user_id } => {
                parts.push(b"leave".to_vec());
                parts.push(user_id.as_bytes().to_vec());
            }
            LogBody::Rotate { epoch, key_commit } => {
                parts.push(b"rotate".to_vec());
                parts.push(epoch.to_be_bytes().to_vec());
                parts.push(key_commit.clone());
            }
            LogBody::Share { object_id, member } => {
                parts.push(b"share".to_vec());
                parts.push(object_id.as_bytes().to_vec());
                member.encode(&mut parts);
            }
            LogBody::Unshare { object_id, user_id } => {
                parts.push(b"unshare".to_vec());
                parts.push(object_id.as_bytes().to_vec());
                parts.push(user_id.as_bytes().to_vec());
            }
            LogBody::RequireSigned { from_seq } => {
                parts.push(b"require-signed".to_vec());
                parts.push(from_seq.to_be_bytes().to_vec());
            }
            LogBody::PqKeys { member } => {
                parts.push(b"pq-keys".to_vec());
                member.encode(&mut parts);
            }
            // Never verified (see `LogBody::Unknown`).
            LogBody::Unknown => parts.push(b"unknown".to_vec()),
        }
        let refs: Vec<&[u8]> = parts.iter().map(|p| p.as_slice()).collect();
        crypto::statement("body", &refs)
    }

    /// The user this entry is about (none for the vault-wide kinds).
    pub fn subject(&self) -> Option<&str> {
        match self {
            LogBody::Add { member } | LogBody::Rekey { member } | LogBody::PqKeys { member } => {
                Some(&member.user_id)
            }
            LogBody::Role { user_id, .. }
            | LogBody::MakeOwner { user_id }
            | LogBody::Remove { user_id }
            | LogBody::Leave { user_id }
            | LogBody::Unshare { user_id, .. } => Some(user_id),
            LogBody::Share { member, .. } => Some(&member.user_id),
            LogBody::Create { .. }
            | LogBody::Checkpoint { .. }
            | LogBody::Rotate { .. }
            | LogBody::RequireSigned { .. }
            | LogBody::Unknown => None,
        }
    }

    /// The post-quantum keys this entry gives `signer` themselves (`Create`,
    /// or `PqKeys` of the signer): its signature is checked with them
    /// (rule 2).
    pub fn own_keys(&self, signer: &str) -> Option<&AccountPq> {
        match self {
            LogBody::Create { owner: m, .. } | LogBody::PqKeys { member: m }
                if m.user_id == signer =>
            {
                m.pq.as_ref()
            }
            _ => None,
        }
    }
}

/// One signed entry of a vault's membership log.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub seq: u64,
    /// Hash of the previous entry (32 zero bytes for the first).
    #[serde(with = "b64")]
    pub prev: Vec<u8>,
    pub signer: String,
    /// Milliseconds since the epoch, as the signer's clock said.
    pub signed_at: i64,
    pub body: LogBody,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
    /// The ML-DSA-87 half of a hybrid signature over the same statement
    /// (#79): required once the log has the signer's post-quantum keys,
    /// refused before (the module's rules 1, 2 and 5).
    #[serde(default, with = "b64::opt", skip_serializing_if = "Option::is_none")]
    pub pq_signature: Option<Vec<u8>>,
}

impl LogEntry {
    /// Sign `body` as the entry after `prev` (`None`: the first entry),
    /// with Ed25519 alone: for a signer without post-quantum keys in the log
    /// ([`LogState::signs_hybrid`]).
    pub fn sign(
        account: &AccountSecret,
        signer: &str,
        vault_id: &str,
        prev: Option<&LogEntry>,
        body: LogBody,
        signed_at: i64,
    ) -> LogEntry {
        Self::sign_as(account, signer, vault_id, prev, body, signed_at, false)
    }

    /// [`LogEntry::sign`] with both halves: for a signer whose post-quantum
    /// keys the log has, or that this entry gives.
    pub fn sign_hybrid(
        account: &AccountSecret,
        signer: &str,
        vault_id: &str,
        prev: Option<&LogEntry>,
        body: LogBody,
        signed_at: i64,
    ) -> LogEntry {
        Self::sign_as(account, signer, vault_id, prev, body, signed_at, true)
    }

    /// [`LogEntry::sign`], with both halves if `hybrid`.
    pub fn sign_as(
        account: &AccountSecret,
        signer: &str,
        vault_id: &str,
        prev: Option<&LogEntry>,
        body: LogBody,
        signed_at: i64,
        hybrid: bool,
    ) -> LogEntry {
        let (seq, prev) = match prev {
            Some(p) => (p.seq + 1, p.hash().to_vec()),
            None => (0, vec![0; 32]),
        };
        let mut e = LogEntry {
            seq,
            prev,
            signer: signer.to_string(),
            signed_at,
            body,
            signature: vec![],
            pq_signature: None,
        };
        let statement = e.statement(vault_id);
        if hybrid {
            let sig = account.sign_hybrid(&statement);
            e.signature = sig.signature;
            e.pq_signature = Some(sig.pq_signature);
        } else {
            e.signature = account.sign(&statement).to_vec();
        }
        e
    }

    fn statement(&self, vault_id: &str) -> Vec<u8> {
        crypto::statement(
            SIG_DOMAIN,
            &[
                vault_id.as_bytes(),
                &self.seq.to_be_bytes(),
                &self.prev,
                self.signer.as_bytes(),
                &self.signed_at.to_be_bytes(),
                &self.body.encode(),
            ],
        )
    }

    /// Check the signature with the signer's account key and, if the
    /// verifier knows it, their ML-DSA key (`ml_dsa`): then both halves are
    /// required; without it, a second half is refused (rules 1 and 5).
    pub fn verify_signature(
        &self,
        vault_id: &str,
        signer: &AccountPublic,
        ml_dsa: Option<&[u8]>,
    ) -> Result<(), LogError> {
        if ml_dsa.is_none() && self.pq_signature.is_some() {
            return Err(LogError::Invalid(
                self.seq,
                "a post-quantum signature by someone without post-quantum keys in the log",
            ));
        }
        keys::verify_hybrid(
            signer,
            ml_dsa,
            &self.statement(vault_id),
            &self.signature,
            self.pq_signature.as_deref(),
        )
        .map_err(|_| LogError::BadSignature(self.seq))
    }

    /// Whether the entry has anything of #79's: a second half, a member's
    /// post-quantum keys, or a `PqKeys` (which an older app can't verify).
    pub fn has_pq(&self) -> bool {
        let listed = match &self.body {
            LogBody::Create { owner: m, .. }
            | LogBody::Add { member: m }
            | LogBody::Rekey { member: m }
            | LogBody::Share { member: m, .. } => m.pq.is_some(),
            LogBody::Checkpoint { members, .. } => members.iter().any(|m| m.pq.is_some()),
            LogBody::PqKeys { .. } => true,
            _ => false,
        };
        listed || self.pq_signature.is_some()
    }

    /// What the next entry's `prev` must be. Covers the second half when
    /// there is one (after the first, which is 64 bytes in every entry that
    /// verifies); entries without one hash as before #79.
    pub fn hash(&self) -> Key32 {
        let mut m = Vec::new();
        m.extend_from_slice(&(self.seq).to_be_bytes());
        m.extend_from_slice(&self.prev);
        m.extend_from_slice(&(self.signer.len() as u32).to_be_bytes());
        m.extend_from_slice(self.signer.as_bytes());
        m.extend_from_slice(&self.signed_at.to_be_bytes());
        m.extend_from_slice(&self.body.encode());
        m.extend_from_slice(&self.signature);
        if let Some(pq) = &self.pq_signature {
            m.extend_from_slice(pq);
        }
        crypto::kdf_hash(HASH_CONTEXT, &m)
    }
}

/// Commitment to a vault key, published in the log: lets members check that
/// the key they were given is the one the owner made. A key is 256 random
/// bits, so the commitment reveals nothing about it.
pub fn key_commitment(vault_id: &str, epoch: u32, key: &VaultKey) -> Vec<u8> {
    let m = crypto::statement("key", &[vault_id.as_bytes(), &epoch.to_be_bytes(), &key.0]);
    crypto::kdf_hash(COMMIT_CONTEXT, &m).to_vec()
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LogError {
    #[error("the membership log is empty")]
    Empty,
    #[error("membership log entry {0} is out of sequence")]
    Sequence(u64),
    #[error("membership log entry {0} does not continue the log (its history was changed)")]
    Fork(u64),
    #[error("membership log entry {0} has an invalid signature")]
    BadSignature(u64),
    #[error("membership log entry {0} is not signed by someone allowed to make it")]
    Signer(u64),
    #[error("membership log entry {0} is not valid here: {1}")]
    Invalid(u64, &'static str),
    #[error("malformed key in the membership log")]
    Key,
    /// Not a security problem: the app is too old for this log.
    #[error("membership log entry {0} is of a kind a newer version of notekpr added")]
    Newer(u64),
}

impl From<CryptoError> for LogError {
    fn from(_: CryptoError) -> Self {
        LogError::Key
    }
}

/// Who started a log, and the account key its first entry pins for them:
/// what [`LogState::verify`] is anchored to. Apps check that key against
/// their own (their vault) or the one they pinned for that person before
/// verifying with it. `None`: no first entry, or one without their keys.
pub fn creator(entries: &[LogEntry]) -> Option<(String, AccountPublic)> {
    let first = entries.first()?;
    let pinned = match &first.body {
        LogBody::Create { owner, .. } => owner,
        LogBody::Checkpoint { members, .. } => {
            members.iter().find(|m| m.user_id == first.signer)?
        }
        _ => return None,
    };
    Some((first.signer.clone(), pinned.public().ok()??))
}

/// The log entries that prove `user` an owner of the vault now, from the
/// log's first entry: the entry that made them an owner, the one that
/// pinned the key they have, and the same for whoever signed those (as
/// they were then), down to the first entry; and the entries that gave
/// those people their post-quantum keys (#79), which their signatures are
/// checked with from there on. In log order; empty if they aren't an owner.
/// The server hands them to the people a single note is shared with, who
/// don't see the log, so that an owner's signature on the note's key can
/// be told from anyone's ([`check_owner_proof`]). They learn only the
/// owners on the way.
pub fn owner_proof(entries: &[LogEntry], user: &str) -> Vec<LogEntry> {
    let Some(first) = entries.first() else {
        return vec![];
    };
    // For each person, as the log goes: the entry that made them an owner
    // (while they are one), the one that pinned their key and the one that
    // gave them post-quantum keys with it; and for each entry, those of its
    // signer when they signed it.
    let mut made: BTreeMap<String, usize> = BTreeMap::new();
    let mut keyed: BTreeMap<String, usize> = BTreeMap::new();
    let mut pqed: BTreeMap<String, usize> = BTreeMap::new();
    let mut needs: Vec<Vec<usize>> = vec![vec![]; entries.len()];
    match &first.body {
        LogBody::Create { owner, .. } => {
            made.insert(owner.user_id.clone(), 0);
            keyed.insert(owner.user_id.clone(), 0);
            if owner.pq.is_some() {
                pqed.insert(owner.user_id.clone(), 0);
            }
        }
        LogBody::Checkpoint { members, .. } => {
            for m in members {
                keyed.insert(m.user_id.clone(), 0);
                if m.role == Role::Owner {
                    made.insert(m.user_id.clone(), 0);
                }
            }
        }
        _ => return vec![],
    }
    for (i, e) in entries.iter().enumerate().skip(1) {
        needs[i] = [
            made.get(&e.signer),
            keyed.get(&e.signer),
            pqed.get(&e.signer),
        ]
        .into_iter()
        .flatten()
        .copied()
        .collect();
        match &e.body {
            LogBody::Add { member } | LogBody::Rekey { member } => {
                keyed.insert(member.user_id.clone(), i);
                if member.pq.is_some() {
                    pqed.insert(member.user_id.clone(), i);
                } else {
                    pqed.remove(&member.user_id);
                }
            }
            LogBody::PqKeys { member } => {
                pqed.insert(member.user_id.clone(), i);
            }
            LogBody::MakeOwner { user_id } => {
                // Owners are made from members with keys: theirs then too.
                needs[i].extend(keyed.get(user_id));
                made.insert(user_id.clone(), i);
            }
            LogBody::Role { user_id, .. }
            | LogBody::Remove { user_id }
            | LogBody::Leave { user_id } => {
                made.remove(user_id);
            }
            _ => {}
        }
    }
    let (Some(&m), Some(&k)) = (made.get(user), keyed.get(user)) else {
        return vec![];
    };
    let mut proof = BTreeSet::new();
    let mut todo = vec![m, k];
    todo.extend(pqed.get(user));
    while let Some(i) = todo.pop() {
        if proof.insert(i) {
            todo.extend(&needs[i]);
        }
    }
    proof.insert(0);
    proof.into_iter().map(|i| entries[i].clone()).collect()
}

/// Where a vault's membership log stood when it was last verified: its
/// last entry. Kept in the person's synced, encrypted preferences
/// (`log_heads`, by vault id) as well as on each device, so that every app
/// of theirs, a new one too, refuses a log that no longer contains it, or
/// the vault shown without a log, as the app that saw it would.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct LogHead {
    pub seq: u64,
    #[serde(with = "b64")]
    pub hash: Vec<u8>,
}

/// Vault id → where its log stood ([`LogHead`]).
pub type LogHeads = BTreeMap<String, LogHead>;

impl LogHead {
    /// Whether `entries` (a whole log) still contain this head.
    pub fn is_in(&self, entries: &[LogEntry]) -> bool {
        entries
            .get(self.seq as usize)
            .is_some_and(|e| e.seq == self.seq && e.hash().as_slice() == self.hash)
    }
}

/// What an owner proof showed ([`check_owner_proof`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvenOwner {
    /// Who signed the log's first entry, and the key it pins for them: the
    /// vault's root, to pin.
    pub root: String,
    pub root_key: AccountPublic,
    /// The key the proof pins for the owner (to verify their signatures
    /// with, rather than the one the server hands out).
    pub key: AccountPublic,
    /// Their post-quantum keys, if the proof gives them (#79): their
    /// signatures then count only with both halves.
    pub pq: Option<AccountPq>,
    /// Every post-quantum key pair the proof gives someone (the owners on
    /// the way, the root): what apps check against their pins
    /// ([`check_pq_pins`], with [`ProvenOwner::pq_bindings`]).
    pub bindings: Vec<(String, AccountPublic, AccountPq)>,
}

impl ProvenOwner {
    pub fn pq_bindings(&self) -> impl Iterator<Item = PqBinding<'_>> {
        self.bindings.iter().map(|(u, a, p)| (u.as_str(), a, p))
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OwnerProofError {
    /// No proof at all: a key whose signer the server can't show an owner
    /// (or the vault has no log yet) never counts.
    #[error("the server showed no proof that whoever gave this key owns the vault")]
    Missing,
    #[error("this vault's history starts with someone else than before")]
    Root,
    #[error("{0} is not shown to be one of this vault's owners")]
    NotOwner(String),
    #[error(transparent)]
    Log(#[from] LogError),
}

/// Check that `proof` ([`owner_proof`]) shows `user` an owner of the vault:
/// its first entry is the vault's, signed by `root` (pinned; `None`: not
/// yet, whoever signed it is the root, trusted on first use), and every
/// later entry is signed by someone it has shown an owner, with the key it
/// pinned for them. An entry left out can't make anyone an owner, so the
/// server can only show owners the log really made (though it can leave out
/// that one was removed since).
///
/// The log's rules for post-quantum keys hold for the people it shows (1,
/// 2, 3 and 5; #79): once it gives someone's keys, their entries need both
/// halves. A `PqKeys` must be for someone it pinned, with that key. In a
/// vault made since #79 the keys are in the entries that make someone a
/// member and an owner, so a proof can't leave them out; in an older one
/// it can leave out a later `PqKeys` (docs/security.md).
pub fn check_owner_proof(
    vault_id: &str,
    root: Option<&str>,
    proof: &[LogEntry],
    user: &str,
) -> Result<ProvenOwner, OwnerProofError> {
    let first = proof.first().ok_or(OwnerProofError::Missing)?;
    if first.seq != 0 {
        return Err(LogError::Sequence(first.seq).into());
    }
    if first.prev != [0u8; 32] {
        return Err(LogError::Fork(0).into());
    }
    let (root_id, root_key) = creator(std::slice::from_ref(first)).ok_or(LogError::Invalid(
        0,
        "a log starts with create or checkpoint",
    ))?;
    if root.is_some_and(|r| r != root_id) {
        return Err(OwnerProofError::Root);
    }
    let own = first.body.own_keys(&first.signer);
    first.verify_signature(vault_id, &root_key, own.map(|p| p.ml_dsa_public.as_slice()))?;
    let mut keys: BTreeMap<String, AccountPublic> = BTreeMap::new();
    // Post-quantum keys that go with the key in `keys`.
    let mut pqs: BTreeMap<String, AccountPq> = BTreeMap::new();
    let mut given = PqGiven::default();
    let mut owners: BTreeSet<String> = BTreeSet::new();
    match &first.body {
        LogBody::Create { owner, .. } => {
            if owner.user_id != first.signer || owner.role != Role::Owner {
                return Err(LogError::Invalid(0, "the creator must be the owner").into());
            }
            given.check(0, owner)?;
            given.give(owner);
            keys.insert(root_id.clone(), root_key.clone());
            if let Some(pq) = &owner.pq {
                pqs.insert(root_id.clone(), pq.clone());
            }
            owners.insert(root_id.clone());
        }
        LogBody::Checkpoint { members, .. } => {
            for m in members {
                if m.pq.is_some() {
                    return Err(
                        LogError::Invalid(0, "a checkpoint carries no post-quantum keys").into(),
                    );
                }
                if let Some(k) = m.public()? {
                    keys.insert(m.user_id.clone(), k);
                    if m.role == Role::Owner {
                        owners.insert(m.user_id.clone());
                    }
                }
            }
        }
        _ => return Err(LogError::Invalid(0, "a log starts with create or checkpoint").into()),
    }
    let mut last = 0;
    for e in &proof[1..] {
        if e.seq <= last {
            return Err(LogError::Sequence(e.seq).into());
        }
        last = e.seq;
        let n = e.seq;
        let key = owners
            .contains(&e.signer)
            .then(|| keys.get(&e.signer))
            .flatten()
            .ok_or(LogError::Signer(n))?;
        let ml_dsa = e
            .body
            .own_keys(&e.signer)
            .or(pqs.get(&e.signer))
            .map(|p| p.ml_dsa_public.clone());
        e.verify_signature(vault_id, key, ml_dsa.as_deref())?;
        match &e.body {
            LogBody::Add { member } | LogBody::Rekey { member } => {
                given.check(n, member)?;
                given.give(member);
                if let Some(k) = member.public()? {
                    keys.insert(member.user_id.clone(), k);
                    match &member.pq {
                        Some(pq) => pqs.insert(member.user_id.clone(), pq.clone()),
                        None => pqs.remove(&member.user_id),
                    };
                }
            }
            LogBody::Share { member, .. } => {
                given.check(n, member)?;
                given.give(member);
            }
            LogBody::PqKeys { member } => {
                let k = member.keys(n)?;
                let pq = member
                    .pq
                    .as_ref()
                    .ok_or(LogError::Invalid(n, "pq_keys gives post-quantum keys"))?;
                pq.check().map_err(LogError::from)?;
                if keys.get(&member.user_id) != Some(&k) {
                    return Err(LogError::Invalid(
                        n,
                        "pq_keys for someone the proof doesn't show with that key",
                    )
                    .into());
                }
                if given.get(&member.user_id, &k).is_some() {
                    return Err(LogError::Invalid(
                        n,
                        "the log has their post-quantum keys already",
                    )
                    .into());
                }
                given.give(member);
                pqs.insert(member.user_id.clone(), pq.clone());
            }
            LogBody::MakeOwner { user_id } if keys.contains_key(user_id) => {
                owners.insert(user_id.clone());
            }
            LogBody::Role { user_id, .. }
            | LogBody::Remove { user_id }
            | LogBody::Leave { user_id } => {
                owners.remove(user_id);
            }
            _ => {}
        }
    }
    match (owners.contains(user), keys.get(user)) {
        (true, Some(k)) => Ok(ProvenOwner {
            root: root_id,
            root_key,
            key: k.clone(),
            pq: pqs.get(user).cloned(),
            bindings: given
                .bindings()
                .map(|(u, a, p)| (u.to_string(), a.clone(), p.clone()))
                .collect(),
        }),
        _ => Err(OwnerProofError::NotOwner(user.to_string())),
    }
}

/// What a verified log says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogState {
    pub vault_id: String,
    pub members: BTreeMap<String, LogMember>,
    /// The vault key epoch as of the log, and each epoch's key commitment
    /// (epochs from before a `Checkpoint` have none).
    pub epoch: u32,
    pub key_commits: BTreeMap<u32, Vec<u8>>,
    /// The last verified entry's sequence number and hash.
    pub head_seq: u64,
    pub head_hash: Key32,
    /// Notes shared with people who are not members: (note, user) → them.
    pub shares: BTreeMap<(String, String), LogMember>,
    /// Content after this log sequence number must be signed.
    pub signed_from: Option<i64>,
    /// Every key ever pinned for someone while they could write the vault,
    /// and for editors of single notes: who may have authored content.
    writers: BTreeMap<String, Vec<AccountPublic>>,
    note_editors: BTreeMap<(String, String), Vec<AccountPublic>>,
    /// Every key ever pinned for a member (any role), and for people single
    /// notes were shared with (either role): who may have commented.
    readers: BTreeMap<String, Vec<AccountPublic>>,
    note_readers: BTreeMap<(String, String), Vec<AccountPublic>>,
    /// Every post-quantum key pair the log gave someone (rule 3).
    pq_given: PqGiven,
}

fn remember(keys: &mut Vec<AccountPublic>, k: AccountPublic) {
    if !keys.contains(&k) {
        keys.push(k);
    }
}

/// The post-quantum keys a log (or an owner proof) has given, by person and
/// the account keys they came with: rule 3. Kept after someone goes, so
/// that the same account comes back with the same keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PqGiven(BTreeMap<String, Vec<(AccountPublic, AccountPq)>>);

impl PqGiven {
    fn get(&self, user: &str, account: &AccountPublic) -> Option<&AccountPq> {
        self.0
            .get(user)?
            .iter()
            .find(|(a, _)| a == account)
            .map(|(_, p)| p)
    }

    /// Rule 3 for an entry (`n`) listing `m`: post-quantum keys only with
    /// account keys, well formed; the same as given before with the same
    /// account keys, and some once any were given for them.
    fn check(&self, n: u64, m: &LogMember) -> Result<(), LogError> {
        let Some(account) = m.public()? else {
            return match m.pq {
                Some(_) => Err(LogError::Invalid(
                    n,
                    "post-quantum keys come with account keys",
                )),
                None => Ok(()),
            };
        };
        if let Some(pq) = &m.pq {
            pq.check()?;
        }
        let Some(given) = self.0.get(&m.user_id) else {
            return Ok(());
        };
        let ok = match (given.iter().find(|(a, _)| *a == account), &m.pq) {
            (Some((_, p)), Some(q)) => p == q,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        if ok {
            Ok(())
        } else {
            Err(LogError::Invalid(
                n,
                "post-quantum keys never change, nor go",
            ))
        }
    }

    fn bindings(&self) -> impl Iterator<Item = PqBinding<'_>> {
        self.0
            .iter()
            .flat_map(|(u, given)| given.iter().map(move |(a, p)| (u.as_str(), a, p)))
    }

    fn give(&mut self, m: &LogMember) {
        if let (Ok(Some(account)), Some(pq)) = (m.public(), &m.pq) {
            let given = self.0.entry(m.user_id.clone()).or_default();
            if !given.iter().any(|(a, _)| *a == account) {
                given.push((account, pq.clone()));
            }
        }
    }
}

impl LogState {
    /// Verify a complete log, starting from its first entry, against the
    /// creator's public key (pinned, or our own if we created the vault).
    pub fn verify(
        vault_id: &str,
        owner_key: &AccountPublic,
        entries: &[LogEntry],
    ) -> Result<LogState, LogError> {
        let first = entries.first().ok_or(LogError::Empty)?;
        if first.seq != 0 {
            return Err(LogError::Sequence(first.seq));
        }
        if first.prev != [0u8; 32] {
            return Err(LogError::Fork(0));
        }
        if first.body == LogBody::Unknown {
            return Err(LogError::Newer(0));
        }
        // Rule 2: a creator's keys in `Create` check its signature.
        let own = first.body.own_keys(&first.signer);
        first.verify_signature(vault_id, owner_key, own.map(|p| p.ml_dsa_public.as_slice()))?;
        let owner = &first.signer;
        let mut pq_given = PqGiven::default();
        let mut state = match &first.body {
            LogBody::Create {
                owner: o,
                key_commit,
            } => {
                if o.user_id != *owner || o.role != Role::Owner || o.keys(0)? != *owner_key {
                    return Err(LogError::Invalid(0, "the creator must be the owner"));
                }
                check_commit(0, key_commit)?;
                pq_given.check(0, o)?;
                pq_given.give(o);
                LogState {
                    vault_id: vault_id.to_string(),
                    members: BTreeMap::from([(owner.clone(), o.clone())]),
                    epoch: 1,
                    key_commits: BTreeMap::from([(1, key_commit.clone())]),
                    head_seq: 0,
                    head_hash: first.hash(),
                    shares: BTreeMap::new(),
                    signed_from: None,
                    writers: BTreeMap::new(),
                    note_editors: BTreeMap::new(),
                    readers: BTreeMap::new(),
                    note_readers: BTreeMap::new(),
                    pq_given,
                }
            }
            LogBody::Checkpoint {
                members,
                epoch,
                key_commit,
            } => {
                check_commit(0, key_commit)?;
                let mut map = BTreeMap::new();
                for m in members {
                    m.public()?;
                    // Its members aren't framed one by one; it only ever
                    // starts a vault from before the log (and #79).
                    if m.pq.is_some() {
                        return Err(LogError::Invalid(
                            0,
                            "a checkpoint carries no post-quantum keys",
                        ));
                    }
                    if map.insert(m.user_id.clone(), m.clone()).is_some() {
                        return Err(LogError::Invalid(0, "a member is listed twice"));
                    }
                }
                let me = map
                    .get(owner)
                    .ok_or(LogError::Invalid(0, "the owner must be a member"))?;
                if me.role != Role::Owner || me.keys(0)? != *owner_key {
                    return Err(LogError::Invalid(0, "the signer must be the owner"));
                }
                if map.values().filter(|m| m.role == Role::Owner).count() != 1 {
                    return Err(LogError::Invalid(0, "a vault has one owner"));
                }
                if *epoch == 0 {
                    return Err(LogError::Invalid(0, "epochs start at 1"));
                }
                LogState {
                    vault_id: vault_id.to_string(),
                    members: map,
                    epoch: *epoch,
                    key_commits: BTreeMap::from([(*epoch, key_commit.clone())]),
                    head_seq: 0,
                    head_hash: first.hash(),
                    shares: BTreeMap::new(),
                    signed_from: None,
                    writers: BTreeMap::new(),
                    note_editors: BTreeMap::new(),
                    readers: BTreeMap::new(),
                    note_readers: BTreeMap::new(),
                    pq_given,
                }
            }
            _ => {
                return Err(LogError::Invalid(
                    0,
                    "a log starts with create or checkpoint",
                ));
            }
        };
        for m in state.members.values().cloned().collect::<Vec<_>>() {
            state.note_writer(&m);
        }
        state.extend(&entries[1..])?;
        Ok(state)
    }

    /// Remember `m`'s key as one that may have authored content (if they
    /// can write) or comments.
    fn note_writer(&mut self, m: &LogMember) {
        let Ok(Some(k)) = m.public() else { return };
        if m.role.can_write() {
            remember(
                self.writers.entry(m.user_id.clone()).or_default(),
                k.clone(),
            );
        }
        remember(self.readers.entry(m.user_id.clone()).or_default(), k);
    }

    /// Verify and apply entries that continue the log (e.g. fetched since
    /// the last verified head).
    pub fn extend(&mut self, entries: &[LogEntry]) -> Result<(), LogError> {
        for e in entries {
            self.apply(e)?;
        }
        Ok(())
    }

    /// Verify and apply the next entry.
    pub fn apply(&mut self, e: &LogEntry) -> Result<(), LogError> {
        if e.seq != self.head_seq + 1 {
            return Err(LogError::Sequence(e.seq));
        }
        if e.prev != self.head_hash {
            return Err(LogError::Fork(e.seq));
        }
        if e.body == LogBody::Unknown {
            return Err(LogError::Newer(e.seq));
        }
        let signer = match &e.body {
            LogBody::Leave { user_id } => {
                if *user_id != e.signer {
                    return Err(LogError::Signer(e.seq));
                }
                self.members
                    .get(user_id)
                    .ok_or(LogError::Invalid(e.seq, "not a member"))?
            }
            _ => self
                .members
                .get(&e.signer)
                .filter(|m| m.role == Role::Owner)
                .ok_or(LogError::Signer(e.seq))?,
        };
        let signer_key = signer.keys(e.seq)?;
        let signer_pq = signer.pq.is_some();
        // Rules 1, 2 and 5: the keys this entry gives its signer, else the
        // ones the log has for them, require both halves.
        let ml_dsa = e
            .body
            .own_keys(&e.signer)
            .or(signer.pq.as_ref())
            .map(|p| p.ml_dsa_public.clone());
        e.verify_signature(&self.vault_id, &signer_key, ml_dsa.as_deref())?;
        let n = e.seq;
        match &e.body {
            LogBody::Create { .. } | LogBody::Checkpoint { .. } => {
                return Err(LogError::Invalid(n, "only the first entry starts the log"));
            }
            LogBody::Add { member } => {
                member.public()?;
                if member.role == Role::Owner {
                    return Err(LogError::Invalid(n, "owners are made from members"));
                }
                if self.members.contains_key(&member.user_id) {
                    return Err(LogError::Invalid(n, "already a member"));
                }
                self.pq_given.check(n, member)?;
                self.pq_given.give(member);
                // Membership supersedes their single-note shares.
                self.shares.retain(|(_, u), _| *u != member.user_id);
                self.members.insert(member.user_id.clone(), member.clone());
                self.note_writer(member);
            }
            LogBody::Role { user_id, role } => {
                if *role == Role::Owner {
                    return Err(LogError::Invalid(n, "owners are made with make_owner"));
                }
                if !self.another_owner(n, user_id)? {
                    return Err(LogError::Invalid(n, "a vault keeps an owner"));
                }
                let m = self.members.get_mut(user_id).expect("a member, checked");
                m.role = role.clone();
                let m = m.clone();
                self.note_writer(&m);
            }
            LogBody::Rekey { member } => {
                member.keys(n)?;
                self.pq_given.check(n, member)?;
                let m = self
                    .members
                    .get_mut(&member.user_id)
                    .ok_or(LogError::Invalid(n, "not a member"))?;
                if member.role != m.role {
                    return Err(LogError::Invalid(n, "a new key keeps the role"));
                }
                if m.role == Role::Owner && member.user_id == e.signer {
                    return Err(LogError::Invalid(
                        n,
                        "another owner pins an owner's new key",
                    ));
                }
                *m = member.clone();
                self.pq_given.give(member);
                self.note_writer(member);
            }
            LogBody::MakeOwner { user_id } => {
                let m = self
                    .members
                    .get_mut(user_id)
                    .ok_or(LogError::Invalid(n, "not a member"))?;
                if m.role == Role::Owner {
                    return Err(LogError::Invalid(n, "already an owner"));
                }
                // Owners sign: they need keys.
                m.keys(n)?;
                // Rule 4: so once every owner has keys, it stays so.
                if signer_pq && m.pq.is_none() {
                    return Err(LogError::Invalid(
                        n,
                        "an owner with post-quantum keys makes owners only of members with them",
                    ));
                }
                m.role = Role::Owner;
                let m = m.clone();
                self.note_writer(&m);
            }
            LogBody::Remove { user_id } | LogBody::Leave { user_id } => {
                if !self.another_owner(n, user_id)? {
                    return Err(LogError::Invalid(n, "the last owner can't leave"));
                }
                self.members.remove(user_id);
            }
            LogBody::Rotate { epoch, key_commit } => {
                check_commit(n, key_commit)?;
                if *epoch != self.epoch + 1 {
                    return Err(LogError::Invalid(n, "epochs go up one at a time"));
                }
                self.epoch = *epoch;
                self.key_commits.insert(*epoch, key_commit.clone());
            }
            LogBody::Share { object_id, member } => {
                let key = member.keys(n)?;
                if self.members.contains_key(&member.user_id) {
                    return Err(LogError::Invalid(
                        n,
                        "members don't need single notes shared",
                    ));
                }
                // Roles from newer releases are kept, and may only read.
                if matches!(member.role, Role::Owner | Role::Admin) {
                    return Err(LogError::Invalid(n, "notes are shared as editor or viewer"));
                }
                self.pq_given.check(n, member)?;
                self.pq_given.give(member);
                let who = (object_id.clone(), member.user_id.clone());
                if member.role == Role::Editor {
                    remember(
                        self.note_editors.entry(who.clone()).or_default(),
                        key.clone(),
                    );
                }
                remember(self.note_readers.entry(who).or_default(), key);
                self.shares
                    .insert((object_id.clone(), member.user_id.clone()), member.clone());
            }
            LogBody::Unshare { object_id, user_id } => {
                if self
                    .shares
                    .remove(&(object_id.clone(), user_id.clone()))
                    .is_none()
                {
                    return Err(LogError::Invalid(n, "the note isn't shared with them"));
                }
            }
            LogBody::RequireSigned { from_seq } => {
                if self.signed_from.is_some() || *from_seq < 0 {
                    return Err(LogError::Invalid(n, "signatures are required once"));
                }
                self.signed_from = Some(*from_seq);
            }
            LogBody::PqKeys { member } => self.write_down_pq(n, member)?,
            LogBody::Unknown => return Err(LogError::Newer(n)),
        }
        self.head_seq = n;
        self.head_hash = e.hash();
        Ok(())
    }

    /// `PqKeys`: `member` as the log lists them (a member; or someone notes
    /// are shared with, on each note it lists them on with these account
    /// keys), now with post-quantum keys, which they didn't have.
    fn write_down_pq(&mut self, n: u64, member: &LogMember) -> Result<(), LogError> {
        let account = member.keys(n)?;
        let Some(pq) = &member.pq else {
            return Err(LogError::Invalid(n, "pq_keys gives post-quantum keys"));
        };
        pq.check()?;
        if self.pq_given.get(&member.user_id, &account).is_some() {
            return Err(LogError::Invalid(
                n,
                "the log has their post-quantum keys already",
            ));
        }
        let not_listed = LogError::Invalid(n, "pq_keys lists someone as the log has them");
        if let Some(m) = self.members.get_mut(&member.user_id) {
            if !m.same_as(member) {
                return Err(not_listed);
            }
            m.pq = Some(pq.clone());
        } else {
            let mut places: Vec<&mut LogMember> = self
                .shares
                .iter_mut()
                .filter(|((_, u), m)| *u == member.user_id && m.same_keys(member))
                .map(|(_, m)| m)
                .collect();
            if !places.iter().any(|m| m.role == member.role) {
                return Err(not_listed);
            }
            for m in places.iter_mut() {
                m.pq = Some(pq.clone());
            }
        }
        self.pq_given.give(member);
        Ok(())
    }

    /// Whether `signer` signs `body` with both halves: once the log has
    /// their post-quantum keys, or when `body` gives them (rules 1, 2 and
    /// 5). Owners' apps sign with [`LogEntry::sign_as`] as this says.
    pub fn signs_hybrid(&self, signer: &str, body: &LogBody) -> bool {
        body.own_keys(signer).is_some() || self.pq(signer).is_some()
    }

    /// A member's post-quantum keys, as the log has them.
    pub fn pq(&self, user_id: &str) -> Option<&AccountPq> {
        self.members.get(user_id)?.pq.as_ref()
    }

    /// Everyone the log has post-quantum keys for now — members, and people
    /// notes are shared with —, with their keys.
    pub fn pq_listed(&self) -> impl Iterator<Item = (&str, &AccountPq)> {
        self.members
            .values()
            .chain(self.shares.values())
            .filter_map(|m| Some((m.user_id.as_str(), m.pq.as_ref()?)))
    }

    /// Every post-quantum key pair the log ever gave someone, people gone
    /// since included: what apps check against their pins
    /// ([`check_pq_pins`]).
    pub fn pq_bindings(&self) -> impl Iterator<Item = PqBinding<'_>> {
        self.pq_given.bindings()
    }

    /// The post-quantum keys the log gave `user_id` with this account key
    /// (as a member, or someone a note is shared with): what keys are sealed
    /// to them with.
    pub fn pq_of(&self, user_id: &str, account: &AccountPublic) -> Option<&AccountPq> {
        self.pq_given.get(user_id, account)
    }

    /// Whom the log lists with account keys but without post-quantum keys,
    /// as it lists them: owners first, then the other members, then people
    /// notes are shared with (once each). Owners' apps write theirs down
    /// (`PqKeys`).
    pub fn lacking_pq(&self) -> Vec<LogMember> {
        let lacking = |m: &&LogMember| m.pq.is_none() && matches!(m.public(), Ok(Some(_)));
        let mut out: Vec<LogMember> = self.owners().filter(lacking).cloned().collect();
        out.extend(
            self.members
                .values()
                .filter(|m| m.role != Role::Owner)
                .filter(lacking)
                .cloned(),
        );
        for m in self.shares.values().filter(lacking) {
            if !out.iter().any(|o| o.user_id == m.user_id && o.same_keys(m)) {
                out.push(m.clone());
            }
        }
        out
    }
}

/// A post-quantum key pair a log or an owner proof gave someone, with the
/// account key it came with: `(user id, account key, keys)`.
pub type PqBinding<'a> = (&'a str, &'a AccountPublic, &'a AccountPq);

/// Check every post-quantum key pair a log or an owner proof gave people
/// ([`LogState::pq_bindings`], [`ProvenOwner::bindings`]: also of people
/// gone since, and its creator, whose keys checked its history) against
/// what an app trusts: its own keys (`me`: its user id, account key and
/// post-quantum keys), the account keys it pinned (`pins`, user → their
/// fingerprint) and the post-quantum keys it pinned (`pq_pins`, user →
/// [`AccountPq::pin`]). A pair that came with another account key than the
/// one pinned for that person is left to the account key's own check (an
/// account reset gives new keys). Someone with other keys than pinned is
/// refused like a changed account key: `Err` names them, and nothing is
/// pinned. Otherwise, keys that came with a pinned account key and had no
/// pin yet are pinned; `Ok(true)`: `pq_pins` changed.
pub fn check_pq_pins<'a>(
    bindings: impl IntoIterator<Item = PqBinding<'a>>,
    me: (&str, &AccountPublic, &AccountPq),
    pins: &BTreeMap<String, String>,
    pq_pins: &mut BTreeMap<String, String>,
) -> Result<bool, String> {
    let mut new = BTreeMap::new();
    for (user, account, pq) in bindings {
        if user == me.0 {
            if account == me.1 && pq != me.2 {
                return Err(user.to_string());
            }
            continue;
        }
        let pinned_account = pins.get(user);
        if pinned_account.is_some_and(|fp| *fp != account.fingerprint()) {
            continue;
        }
        let pin = pq.pin();
        match pq_pins.get(user).or(new.get(user)) {
            Some(p) if *p != pin => return Err(user.to_string()),
            Some(_) => {}
            None if pinned_account.is_some() => {
                new.insert(user.to_string(), pin);
            }
            None => {}
        }
    }
    let changed = !new.is_empty();
    pq_pins.extend(new);
    Ok(changed)
}

impl LogState {
    pub fn member(&self, user_id: &str) -> Option<&LogMember> {
        self.members.get(user_id)
    }

    /// The vault's owners: each signs changes and gives out keys.
    pub fn owners(&self) -> impl Iterator<Item = &LogMember> {
        self.members.values().filter(|m| m.role == Role::Owner)
    }

    pub fn is_owner(&self, user_id: &str) -> bool {
        self.members
            .get(user_id)
            .is_some_and(|m| m.role == Role::Owner)
    }

    /// Whether member `user_id` may stop being an owner (leave, be removed,
    /// be given another role): they aren't one, or another stays.
    fn another_owner(&self, n: u64, user_id: &str) -> Result<bool, LogError> {
        let m = self
            .members
            .get(user_id)
            .ok_or(LogError::Invalid(n, "not a member"))?;
        Ok(m.role != Role::Owner || self.owners().any(|o| o.user_id != user_id))
    }

    /// Who may have authored the vault's content.
    pub fn authors(&self) -> Authors {
        Authors {
            vault_id: self.vault_id.clone(),
            signed_from: self.signed_from,
            writers: self.writers.clone(),
            note_editors: self.note_editors.clone(),
            readers: self.readers.clone(),
            note_readers: self.note_readers.clone(),
        }
    }

    /// Whether a member's role and key are what the log says.
    pub fn vouches_for(&self, user_id: &str, role: Role, key: &AccountPublic) -> bool {
        self.members
            .get(user_id)
            .is_some_and(|m| m.role == role && m.public().ok().flatten().is_some_and(|k| k == *key))
    }

    /// Check a vault key against the log: `Ok(true)` if its epoch's
    /// commitment matches, `Ok(false)` if the log has no commitment for that
    /// epoch (from before a checkpoint), an error if it doesn't match or the
    /// epoch is newer than the log or 0 (a key the owner never announced:
    /// epochs start at 1).
    pub fn check_key(&self, epoch: u32, key: &VaultKey) -> Result<bool, KeyCheckError> {
        if epoch == 0 || epoch > self.epoch {
            return Err(KeyCheckError::Unannounced(epoch));
        }
        match self.key_commits.get(&epoch) {
            Some(c) if *c == key_commitment(&self.vault_id, epoch, key) => Ok(true),
            Some(_) => Err(KeyCheckError::Mismatch(epoch)),
            None => Ok(false),
        }
    }
}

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

// ---------------------------------------------------------------- authorship

const UPDATE_DOMAIN: &str = "notekpr/v1/sig/update";
const SNAPSHOT_DOMAIN: &str = "notekpr/v1/sig/snapshot";

fn update_statement(vault_id: &str, object_id: &str, payload: &[u8]) -> Vec<u8> {
    crypto::statement(
        UPDATE_DOMAIN,
        &[vault_id.as_bytes(), object_id.as_bytes(), payload],
    )
}

fn snapshot_statement(vault_id: &str, object_id: &str, covers_seq: i64, payload: &[u8]) -> Vec<u8> {
    crypto::statement(
        SNAPSHOT_DOMAIN,
        &[
            vault_id.as_bytes(),
            object_id.as_bytes(),
            &covers_seq.to_be_bytes(),
            payload,
        ],
    )
}

/// The author's signature over an update's ciphertext.
pub fn sign_update(
    account: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    payload: &[u8],
) -> Vec<u8> {
    account
        .sign(&update_statement(vault_id, object_id, payload))
        .to_vec()
}

/// The author's signature over a snapshot (its ciphertext and what it covers).
pub fn sign_snapshot(
    account: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    covers_seq: i64,
    payload: &[u8],
) -> Vec<u8> {
    account
        .sign(&snapshot_statement(
            vault_id, object_id, covers_seq, payload,
        ))
        .to_vec()
}

pub fn verify_update(
    key: &AccountPublic,
    vault_id: &str,
    object_id: &str,
    payload: &[u8],
    signature: &[u8],
) -> bool {
    crypto::ed25519_verify(
        &key.sign_public,
        &update_statement(vault_id, object_id, payload),
        signature,
    )
    .is_ok()
}

pub fn verify_snapshot(
    key: &AccountPublic,
    vault_id: &str,
    object_id: &str,
    covers_seq: i64,
    payload: &[u8],
    signature: &[u8],
) -> bool {
    crypto::ed25519_verify(
        &key.sign_public,
        &snapshot_statement(vault_id, object_id, covers_seq, payload),
        signature,
    )
    .is_ok()
}

/// Who may have authored a vault's content, from its log: every key pinned
/// for someone while they could write the vault, and for editors of single
/// notes (that note only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Authors {
    vault_id: String,
    signed_from: Option<i64>,
    writers: BTreeMap<String, Vec<AccountPublic>>,
    note_editors: BTreeMap<(String, String), Vec<AccountPublic>>,
    readers: BTreeMap<String, Vec<AccountPublic>>,
    note_readers: BTreeMap<(String, String), Vec<AccountPublic>>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthorError {
    #[error("a change wasn't signed by its author, but this vault requires it")]
    Unsigned,
    #[error("a change claims to be by {0} but doesn't carry their signature")]
    BadSignature(String),
    #[error("a change is signed by {0}, who could never write here")]
    NotAWriter(String),
}

impl AuthorError {
    /// A newer copy of the log might allow it (the author was added, or got
    /// a new key, after our copy): check again after reloading the log.
    pub fn may_be_outdated(&self) -> bool {
        !matches!(self, AuthorError::Unsigned)
    }
}

impl Authors {
    fn keys<'a>(&'a self, object_id: &str, author: &str) -> Vec<&'a AccountPublic> {
        // Anyone who can read a note may comment on it.
        if let Some(note) = crate::protocol::comments_note(object_id) {
            return self.comment_keys(note, author);
        }
        let mut keys: Vec<&AccountPublic> =
            self.writers.get(author).into_iter().flatten().collect();
        keys.extend(
            self.note_editors
                .get(&(object_id.to_string(), author.to_string()))
                .into_iter()
                .flatten(),
        );
        keys
    }

    fn check(
        &self,
        object_id: &str,
        author: &str,
        required: bool,
        signature: Option<&[u8]>,
        verify: impl Fn(&AccountPublic, &[u8]) -> bool,
    ) -> Result<(), AuthorError> {
        let Some(sig) = signature else {
            return if required {
                Err(AuthorError::Unsigned)
            } else {
                Ok(())
            };
        };
        let keys = self.keys(object_id, author);
        if keys.is_empty() {
            // Content from before the log may be signed by people it doesn't
            // know (e.g. a note shared before it started).
            return if required {
                Err(AuthorError::NotAWriter(author.to_string()))
            } else {
                Ok(())
            };
        }
        if keys.iter().any(|k| verify(k, sig)) {
            Ok(())
        } else {
            Err(AuthorError::BadSignature(author.to_string()))
        }
    }

    /// Whether the note was ever shared on its own with someone who could
    /// edit it, as far as the log goes back: they couldn't see the vault's
    /// other files, but may have linked them into it (a public copy carries
    /// no files then, `crate::public::plan`).
    pub fn had_note_editors(&self, note_id: &str) -> bool {
        self.note_editors.keys().any(|(n, _)| n == note_id)
    }

    /// As if from a log that shared each `(note, user)` in `note_editors`
    /// with them as an editor, and had nobody else.
    #[cfg(test)]
    pub(crate) fn for_tests(vault_id: &str, note_editors: &[(&str, &str)]) -> Authors {
        Authors {
            vault_id: vault_id.to_string(),
            signed_from: None,
            writers: BTreeMap::new(),
            note_editors: note_editors
                .iter()
                .map(|(n, u)| ((n.to_string(), u.to_string()), vec![]))
                .collect(),
            readers: BTreeMap::new(),
            note_readers: BTreeMap::new(),
        }
    }

    /// Keys `user` may have signed comments on note `note_id` with: those of
    /// any member, and of people the note was shared with.
    pub fn comment_keys<'a>(&'a self, note_id: &str, user: &str) -> Vec<&'a AccountPublic> {
        let mut keys: Vec<&AccountPublic> = self.readers.get(user).into_iter().flatten().collect();
        keys.extend(
            self.note_readers
                .get(&(note_id.to_string(), user.to_string()))
                .into_iter()
                .flatten(),
        );
        keys
    }

    /// Check an update the server says `author` wrote, at log sequence `seq`
    /// (the server's word: it only matters below a cut-off other than 0).
    pub fn check_update(
        &self,
        object_id: &str,
        seq: i64,
        author: &str,
        payload: &[u8],
        signature: Option<&[u8]>,
    ) -> Result<(), AuthorError> {
        let required = self.signed_from.is_some_and(|f| f == 0 || seq > f);
        self.check(object_id, author, required, signature, |k, sig| {
            verify_update(k, &self.vault_id, object_id, payload, sig)
        })
    }

    /// Check a snapshot the server says `author` made, covering `covers_seq`.
    pub fn check_snapshot(
        &self,
        object_id: &str,
        covers_seq: i64,
        author: &str,
        payload: &[u8],
        signature: Option<&[u8]>,
    ) -> Result<(), AuthorError> {
        let required = self.signed_from.is_some_and(|f| f == 0 || covers_seq > f);
        self.check(object_id, author, required, signature, |k, sig| {
            verify_snapshot(k, &self.vault_id, object_id, covers_seq, payload, sig)
        })
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum KeyCheckError {
    #[error("the vault key of epoch {0} is not the one the owner made")]
    Mismatch(u32),
    #[error("the vault key of epoch {0} was never announced by the owner")]
    Unannounced(u32),
}

fn check_commit(seq: u64, c: &[u8]) -> Result<(), LogError> {
    if c.len() == 32 {
        Ok(())
    } else {
        Err(LogError::Invalid(seq, "a key commitment has 32 bytes"))
    }
}

fn key32(b: &[u8]) -> Result<Key32, LogError> {
    b.try_into().map_err(|_| LogError::Key)
}

/// What a role is signed as: its name, as written, so entries naming a role
/// from a newer release ([`Role::Other`]) still verify.
fn role_tag(r: &Role) -> &[u8] {
    r.as_str().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Person {
        id: String,
        secret: AccountSecret,
    }

    fn person(id: &str) -> Person {
        Person {
            id: id.into(),
            secret: AccountSecret::generate(),
        }
    }

    fn member(p: &Person, role: Role) -> LogMember {
        LogMember::new(&p.id, role, &p.secret.public())
    }

    const V: &str = "vault1";

    fn created(owner: &Person) -> (Vec<LogEntry>, VaultKey) {
        let k1 = VaultKey::generate();
        let e = LogEntry::sign(
            &owner.secret,
            &owner.id,
            V,
            None,
            LogBody::Create {
                owner: member(owner, Role::Owner),
                key_commit: key_commitment(V, 1, &k1),
            },
            1,
        );
        (vec![e], k1)
    }

    fn append(log: &mut Vec<LogEntry>, by: &Person, body: LogBody) {
        let e = LogEntry::sign(&by.secret, &by.id, V, log.last(), body, 2);
        log.push(e);
    }

    #[test]
    fn a_log_tracks_members_roles_and_keys() {
        let (alice, bob, carol) = (person("alice"), person("bob"), person("carol"));
        let (mut log, k1) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Editor),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&carol, Role::Viewer),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Role {
                user_id: "carol".into(),
                role: Role::Editor,
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Remove {
                user_id: "bob".into(),
            },
        );
        let k2 = VaultKey::generate();
        append(
            &mut log,
            &alice,
            LogBody::Rotate {
                epoch: 2,
                key_commit: key_commitment(V, 2, &k2),
            },
        );
        append(
            &mut log,
            &carol,
            LogBody::Leave {
                user_id: "carol".into(),
            },
        );
        let s = LogState::verify(V, &alice.secret.public(), &log).unwrap();
        assert_eq!(s.members.keys().collect::<Vec<_>>(), vec!["alice"]);
        assert_eq!(s.epoch, 2);
        assert_eq!(s.check_key(1, &k1), Ok(true));
        assert_eq!(s.check_key(2, &k2), Ok(true));
        assert_eq!(s.check_key(2, &k1), Err(KeyCheckError::Mismatch(2)));
        assert_eq!(s.check_key(3, &k2), Err(KeyCheckError::Unannounced(3)));
        // Epochs start at 1: a key "from before" the first one is the server's.
        assert_eq!(s.check_key(0, &k1), Err(KeyCheckError::Unannounced(0)));
        assert_eq!(s.head_seq, 6);
    }

    #[test]
    fn roles_from_newer_releases_verify_as_written_and_may_only_read() {
        let (alice, carol, dave, rita) = (
            person("alice"),
            person("carol"),
            person("dave"),
            person("rita"),
        );
        let other = |name: &str| Role::Other(name.into());
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&dave, other("commenter")),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&carol, Role::Editor),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Role {
                user_id: "carol".into(),
                role: other("auditor"),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Share {
                object_id: "n9".into(),
                member: member(&rita, other("commenter")),
            },
        );
        append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
        // As an app of this release reads what a newer one wrote.
        let json = serde_json::to_string(&log).unwrap();
        let read: Vec<LogEntry> = serde_json::from_str(&json).unwrap();
        let s = LogState::verify(V, &alice.secret.public(), &read).unwrap();
        assert_eq!(s.member("dave").unwrap().role, other("commenter"));
        assert_eq!(s.member("carol").unwrap().role, other("auditor"));

        // They may comment, but nothing they write is theirs to write.
        let a = s.authors();
        let sig = sign_update(&dave.secret, V, "n1", b"ciphertext");
        assert_eq!(
            a.check_update("n1", 9, "dave", b"ciphertext", Some(&sig)),
            Err(AuthorError::NotAWriter("dave".into()))
        );
        assert!(!a.comment_keys("n1", "dave").is_empty());
        let sig = sign_update(&rita.secret, V, "n9", b"ciphertext");
        assert!(
            a.check_update("n9", 9, "rita", b"ciphertext", Some(&sig))
                .is_err()
        );
        assert!(!a.comment_keys("n9", "rita").is_empty());

        // The name is signed: a server can't turn it into a known role.
        let forged: Vec<LogEntry> =
            serde_json::from_str(&json.replace("\"commenter\"", "\"editor\"")).unwrap();
        assert!(LogState::verify(V, &alice.secret.public(), &forged).is_err());
    }

    #[test]
    fn entries_of_kinds_from_newer_releases_stop_the_check_plainly() {
        let (alice, bob) = (person("alice"), person("bob"));
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Editor),
            },
        );
        // As a newer release writes one, signed.
        let mut json = serde_json::to_value(&log).unwrap();
        json[1]["body"] = serde_json::json!({ "kind": "transfer", "to": "bob" });
        let read: Vec<LogEntry> = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(read[1].body, LogBody::Unknown);
        assert_eq!(
            LogState::verify(V, &alice.secret.public(), &read).err(),
            Some(LogError::Newer(1))
        );
        // Also as the first entry.
        json[0]["body"] = serde_json::json!({ "kind": "genesis" });
        let read: Vec<LogEntry> = serde_json::from_value(json).unwrap();
        assert_eq!(
            LogState::verify(V, &alice.secret.public(), &read).err(),
            Some(LogError::Newer(0))
        );
    }

    #[test]
    fn admins_are_signed_members_who_write_but_never_get_single_notes() {
        let (alice, bob, carol, dave) = (
            person("alice"),
            person("bob"),
            person("carol"),
            person("dave"),
        );
        let anchor = alice.secret.public();
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Admin),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&carol, Role::Viewer),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Role {
                user_id: "carol".into(),
                role: Role::Admin,
            },
        );
        append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert!(s.vouches_for("bob", Role::Admin, &bob.secret.public()));
        assert!(!s.vouches_for("bob", Role::Editor, &bob.secret.public()));
        assert_eq!(s.member("carol").unwrap().role, Role::Admin);

        // Admins write: what they sign is theirs.
        let sig = sign_update(&carol.secret, V, "n1", b"ciphertext");
        assert_eq!(
            s.authors()
                .check_update("n1", 5, "carol", b"ciphertext", Some(&sig)),
            Ok(())
        );

        // The role is signed: a server can't make an editor of an admin, or
        // the other way round.
        let mut forged = log.clone();
        if let LogBody::Add { member } = &mut forged[1].body {
            member.role = Role::Editor;
        }
        assert_eq!(
            LogState::verify(V, &anchor, &forged),
            Err(LogError::BadSignature(1))
        );

        // A single note is shared as editor or viewer, never as admin.
        append(
            &mut log,
            &alice,
            LogBody::Share {
                object_id: "n1".into(),
                member: member(&dave, Role::Admin),
            },
        );
        assert_eq!(
            LogState::verify(V, &anchor, &log),
            Err(LogError::Invalid(5, "notes are shared as editor or viewer"))
        );
    }

    #[test]
    fn the_server_cannot_add_anyone_or_change_history() {
        let (alice, bob, mallory) = (person("alice"), person("bob"), person("mallory"));
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Editor),
            },
        );
        let anchor = alice.secret.public();

        // An entry signed by anyone but the owner.
        let mut forged = log.clone();
        append(
            &mut forged,
            &mallory,
            LogBody::Add {
                member: member(&mallory, Role::Editor),
            },
        );
        assert_eq!(
            LogState::verify(V, &anchor, &forged),
            Err(LogError::Signer(2))
        );
        let mut forged = log.clone();
        let e = LogEntry::sign(
            &mallory.secret,
            "alice",
            V,
            log.last(),
            LogBody::Add {
                member: member(&mallory, Role::Editor),
            },
            3,
        );
        forged.push(e);
        assert_eq!(
            LogState::verify(V, &anchor, &forged),
            Err(LogError::BadSignature(2))
        );

        // A changed entry, a dropped entry, a swapped key, another vault.
        let mut changed = log.clone();
        if let LogBody::Add { member } = &mut changed[1].body {
            member.role = Role::Viewer;
        }
        assert_eq!(
            LogState::verify(V, &anchor, &changed),
            Err(LogError::BadSignature(1))
        );
        let mut dropped = log.clone();
        append(
            &mut dropped,
            &alice,
            LogBody::Remove {
                user_id: "bob".into(),
            },
        );
        dropped.remove(1);
        assert!(LogState::verify(V, &anchor, &dropped).is_err());
        let mut swapped = log.clone();
        if let LogBody::Add { member } = &mut swapped[1].body {
            member.enc_public = mallory.secret.public().enc_public.to_vec();
        }
        assert!(LogState::verify(V, &anchor, &swapped).is_err());
        assert!(LogState::verify("other", &anchor, &log).is_err());
        // A log made by someone else for the owner's vault.
        let (fake, _) = created(&mallory);
        assert!(LogState::verify(V, &anchor, &fake).is_err());

        // A fork: the client verified one history, the server continues
        // another (both signed by the owner at some point).
        let mut ours = LogState::verify(V, &anchor, &log).unwrap();
        let mut theirs = log[..1].to_vec();
        append(
            &mut theirs,
            &alice,
            LogBody::Add {
                member: member(&mallory, Role::Editor),
            },
        );
        append(
            &mut theirs,
            &alice,
            LogBody::Remove {
                user_id: "mallory".into(),
            },
        );
        assert_eq!(ours.extend(&theirs[2..]), Err(LogError::Fork(2)));
        assert_eq!(ours.extend(&theirs[1..]), Err(LogError::Sequence(1)));
    }

    #[test]
    fn rules_are_enforced() {
        let (alice, bob) = (person("alice"), person("bob"));
        let anchor = alice.secret.public();
        let check = |body: LogBody, signer: &Person| {
            let (mut log, _) = created(&alice);
            append(
                &mut log,
                &alice,
                LogBody::Add {
                    member: member(&bob, Role::Editor),
                },
            );
            append(&mut log, signer, body);
            LogState::verify(V, &anchor, &log)
        };
        assert!(
            check(
                LogBody::Add {
                    member: member(&bob, Role::Viewer)
                },
                &alice
            )
            .is_err(),
            "twice"
        );
        assert!(
            check(
                LogBody::Remove {
                    user_id: "alice".into()
                },
                &alice
            )
            .is_err(),
            "owner"
        );
        assert!(
            check(
                LogBody::Role {
                    user_id: "bob".into(),
                    role: Role::Owner
                },
                &alice
            )
            .is_err()
        );
        assert!(
            check(
                LogBody::Leave {
                    user_id: "bob".into()
                },
                &alice
            )
            .is_err(),
            "leave is self-signed"
        );
        assert!(
            check(
                LogBody::Leave {
                    user_id: "bob".into()
                },
                &bob
            )
            .is_ok()
        );
        assert!(
            check(
                LogBody::Remove {
                    user_id: "bob".into()
                },
                &bob
            )
            .is_err(),
            "only the owner removes"
        );
        let c = key_commitment(V, 3, &VaultKey::generate());
        assert!(
            check(
                LogBody::Rotate {
                    epoch: 3,
                    key_commit: c
                },
                &alice
            )
            .is_err(),
            "skipped an epoch"
        );
        let new_bob = person("bob");
        assert!(
            check(
                LogBody::Rekey {
                    member: member(&new_bob, Role::Editor)
                },
                &alice
            )
            .is_ok()
        );
        assert!(
            check(
                LogBody::Rekey {
                    member: member(&new_bob, Role::Viewer)
                },
                &alice
            )
            .is_err()
        );
    }

    #[test]
    fn owners_are_equal_and_a_vault_keeps_one() {
        let (alice, bob, carol, dave) = (
            person("alice"),
            person("bob"),
            person("carol"),
            person("dave"),
        );
        let anchor = alice.secret.public();
        let (mut log, _) = created(&alice);
        for p in [&bob, &carol] {
            append(
                &mut log,
                &alice,
                LogBody::Add {
                    member: member(p, Role::Editor),
                },
            );
        }
        let check = |log: &[LogEntry], by: &Person, body: LogBody| {
            let mut log = log.to_vec();
            append(&mut log, by, body);
            LogState::verify(V, &anchor, &log)
        };
        let owner = |id: &str| LogBody::MakeOwner { user_id: id.into() };
        // Only an owner makes owners, of members with keys; owners aren't
        // added or given the role any other way.
        assert_eq!(check(&log, &bob, owner("bob")), Err(LogError::Signer(3)));
        assert!(check(&log, &alice, owner("dave")).is_err(), "not a member");
        assert!(check(&log, &alice, owner("alice")).is_err(), "already one");
        assert!(
            check(
                &log,
                &alice,
                LogBody::Add {
                    member: member(&dave, Role::Owner)
                }
            )
            .is_err()
        );
        let mut pending = log.clone();
        append(
            &mut pending,
            &alice,
            LogBody::Add {
                member: LogMember::pending("dave", Role::Editor),
            },
        );
        assert!(check(&pending, &alice, owner("dave")).is_err(), "no keys");
        append(&mut log, &alice, owner("bob"));
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert!(s.is_owner("bob") && s.is_owner("alice") && !s.is_owner("carol"));
        assert_eq!(s.owners().count(), 2);

        // Bob signs as an owner, and may remove the one who made him owner:
        // owners are equal. The log still verifies from its creator.
        append(&mut log, &bob, owner("carol"));
        append(
            &mut log,
            &bob,
            LogBody::Role {
                user_id: "alice".into(),
                role: Role::Editor,
            },
        );
        append(
            &mut log,
            &carol,
            LogBody::Remove {
                user_id: "alice".into(),
            },
        );
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert_eq!(
            s.owners().map(|m| m.user_id.as_str()).collect::<Vec<_>>(),
            vec!["bob", "carol"]
        );
        assert_eq!(creator(&log), Some(("alice".to_string(), anchor.clone())));
        // Alice, gone, signs nothing any more.
        assert_eq!(
            check(&log, &alice, owner("alice")),
            Err(LogError::Signer(7))
        );

        // An owner leaves or is demoted only while another stays.
        let mut last = log.clone();
        append(
            &mut last,
            &bob,
            LogBody::Leave {
                user_id: "bob".into(),
            },
        );
        LogState::verify(V, &anchor, &last).unwrap();
        for (by, body) in [
            (
                &carol,
                LogBody::Leave {
                    user_id: "carol".into(),
                },
            ),
            (
                &carol,
                LogBody::Remove {
                    user_id: "carol".into(),
                },
            ),
            (
                &carol,
                LogBody::Role {
                    user_id: "carol".into(),
                    role: Role::Viewer,
                },
            ),
        ] {
            assert!(check(&last, by, body).is_err(), "the last owner stays");
        }

        // An owner's new key is pinned by another owner, never by the owner.
        let new_bob = person("bob");
        let rekey = LogBody::Rekey {
            member: member(&new_bob, Role::Owner),
        };
        assert!(check(&log, &bob, rekey.clone()).is_err());
        let mut rekeyed = log.clone();
        append(&mut rekeyed, &carol, rekey);
        let s = LogState::verify(V, &anchor, &rekeyed).unwrap();
        assert!(s.vouches_for("bob", Role::Owner, &new_bob.secret.public()));
        // And the old key signs nothing then.
        assert_eq!(
            check(&rekeyed, &bob, owner("alice")),
            Err(LogError::BadSignature(8))
        );
    }

    #[test]
    fn the_creator_is_named_with_the_key_the_log_pins() {
        let alice = person("alice");
        assert_eq!(creator(&[]), None);
        let (log, _) = created(&alice);
        assert_eq!(
            creator(&log),
            Some(("alice".to_string(), alice.secret.public()))
        );
        let checkpoint = LogEntry::sign(
            &alice.secret,
            "alice",
            V,
            None,
            LogBody::Checkpoint {
                members: vec![member(&alice, Role::Owner)],
                epoch: 1,
                key_commit: key_commitment(V, 1, &VaultKey::generate()),
            },
            1,
        );
        assert_eq!(
            creator(&[checkpoint]),
            Some(("alice".to_string(), alice.secret.public()))
        );
    }

    #[test]
    fn people_without_keys_yet_get_them_pinned_later() {
        let (alice, bob) = (person("alice"), person("bob"));
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: LogMember::pending("bob", Role::Editor),
            },
        );
        let s = LogState::verify(V, &alice.secret.public(), &log).unwrap();
        assert!(!s.vouches_for("bob", Role::Editor, &bob.secret.public()));
        append(
            &mut log,
            &alice,
            LogBody::Rekey {
                member: member(&bob, Role::Editor),
            },
        );
        let s = LogState::verify(V, &alice.secret.public(), &log).unwrap();
        assert!(s.vouches_for("bob", Role::Editor, &bob.secret.public()));
        // Leaving needs keys to sign with: a pending member can't sign.
        let (mut log2, _) = created(&alice);
        append(
            &mut log2,
            &alice,
            LogBody::Add {
                member: LogMember::pending("bob", Role::Editor),
            },
        );
        append(
            &mut log2,
            &bob,
            LogBody::Leave {
                user_id: "bob".into(),
            },
        );
        assert!(LogState::verify(V, &alice.secret.public(), &log2).is_err());
    }

    #[test]
    fn a_checkpoint_starts_the_log_of_an_existing_vault() {
        let (alice, bob) = (person("alice"), person("bob"));
        let k3 = VaultKey::generate();
        let e = LogEntry::sign(
            &alice.secret,
            "alice",
            V,
            None,
            LogBody::Checkpoint {
                members: vec![member(&alice, Role::Owner), member(&bob, Role::Viewer)],
                epoch: 3,
                key_commit: key_commitment(V, 3, &k3),
            },
            1,
        );
        let s = LogState::verify(V, &alice.secret.public(), &[e]).unwrap();
        assert!(s.vouches_for("bob", Role::Viewer, &bob.secret.public()));
        assert!(!s.vouches_for("bob", Role::Editor, &bob.secret.public()));
        assert_eq!(s.check_key(3, &k3), Ok(true));
        assert_eq!(
            s.check_key(2, &k3),
            Ok(false),
            "older epochs have no commitment"
        );
    }

    /// People a note is shared with don't see the log: an owner proof shows
    /// them that whoever signed the note's key is an owner, from the log's
    /// first entry, entry by entry. Nothing the server leaves out or makes
    /// up passes, once they know where the vault's history starts.
    #[test]
    fn an_owner_proof_shows_who_owns_the_vault() {
        let (alice, bob, carol, dave, eve) = (
            person("alice"),
            person("bob"),
            person("carol"),
            person("dave"),
            person("eve"),
        );
        let (mut log, _) = created(&alice);
        let add = |log: &mut Vec<LogEntry>, by: &Person, who: &Person| {
            append(
                log,
                by,
                LogBody::Add {
                    member: member(who, Role::Editor),
                },
            )
        };
        let make_owner = |log: &mut Vec<LogEntry>, by: &Person, who: &Person| {
            append(
                log,
                by,
                LogBody::MakeOwner {
                    user_id: who.id.clone(),
                },
            )
        };
        add(&mut log, &alice, &bob);
        add(&mut log, &alice, &dave);
        make_owner(&mut log, &alice, &bob);
        append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
        add(&mut log, &bob, &carol);
        make_owner(&mut log, &bob, &carol);
        LogState::verify(V, &alice.secret.public(), &log).unwrap();

        // Carol, made an owner by Bob, made one by Alice: just those entries.
        let proof = owner_proof(&log, "carol");
        let seqs: Vec<u64> = proof.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![0, 1, 3, 5, 6]);
        let ok = check_owner_proof(V, Some("alice"), &proof, "carol").unwrap();
        assert_eq!(ok.key, carol.secret.public());
        assert_eq!(
            (ok.root.as_str(), &ok.root_key),
            ("alice", &alice.secret.public())
        );
        // The first time, whoever started the log is taken as its root.
        assert_eq!(check_owner_proof(V, None, &proof, "carol").unwrap(), ok);
        // The root needs none.
        assert_eq!(owner_proof(&log, "alice").len(), 1);
        // Not an owner: no proof, which never counts, not even for the
        // root; one meant for someone else shows nothing.
        assert!(owner_proof(&log, "dave").is_empty());
        for root in [None, Some("alice")] {
            assert_eq!(
                check_owner_proof(V, root, &[], "alice"),
                Err(OwnerProofError::Missing)
            );
        }
        assert_eq!(
            check_owner_proof(V, Some("alice"), &proof, "dave"),
            Err(OwnerProofError::NotOwner("dave".into()))
        );

        // An entry left out: Carol isn't shown an owner.
        let gap: Vec<LogEntry> = proof.iter().filter(|e| e.seq != 6).cloned().collect();
        assert_eq!(
            check_owner_proof(V, Some("alice"), &gap, "carol"),
            Err(OwnerProofError::NotOwner("carol".into()))
        );
        // Or the one that made Bob an owner: his entries don't count.
        let gap: Vec<LogEntry> = proof.iter().filter(|e| e.seq != 3).cloned().collect();
        assert_eq!(
            check_owner_proof(V, Some("alice"), &gap, "carol"),
            Err(OwnerProofError::Log(LogError::Signer(5)))
        );
        // A changed entry: Eve's key in place of Carol's.
        let mut forged = proof.clone();
        forged[3].body = LogBody::Add {
            member: LogMember::new("carol", Role::Editor, &eve.secret.public()),
        };
        assert_eq!(
            check_owner_proof(V, Some("alice"), &forged, "carol"),
            Err(OwnerProofError::Log(LogError::BadSignature(5)))
        );
        // Out of order.
        let mut shuffled = proof.clone();
        shuffled.swap(3, 4);
        assert!(check_owner_proof(V, Some("alice"), &shuffled, "carol").is_err());

        // A history the server made up, starting with an account of its own.
        let (mut fake, _) = created(&eve);
        add(&mut fake, &eve, &carol);
        make_owner(&mut fake, &eve, &carol);
        let made_up = owner_proof(&fake, "carol");
        assert_eq!(
            check_owner_proof(V, Some("alice"), &made_up, "carol"),
            Err(OwnerProofError::Root)
        );

        // A new key, pinned by another owner: the proof has it.
        let carol2 = Person {
            id: "carol".into(),
            secret: AccountSecret::generate(),
        };
        append(
            &mut log,
            &bob,
            LogBody::Rekey {
                member: member(&carol2, Role::Owner),
            },
        );
        let ok = check_owner_proof(V, Some("alice"), &owner_proof(&log, "carol"), "carol").unwrap();
        assert_eq!(ok.key, carol2.secret.public());
        // Demoted: no longer shown an owner.
        append(
            &mut log,
            &alice,
            LogBody::Role {
                user_id: "carol".into(),
                role: Role::Editor,
            },
        );
        assert!(owner_proof(&log, "carol").is_empty());
    }

    /// A vault signed from its start (cut-off 0): no position the server
    /// gives content makes it exempt, so a viewer's unsigned writing
    /// passed off as old, at 0 or anywhere, is refused. With a later
    /// cut-off, what is below it stays exempt (vaults from before
    /// signatures).
    #[test]
    fn a_vault_signed_from_its_start_exempts_nothing() {
        let (alice, vic) = (person("alice"), person("vic"));
        let anchor = alice.secret.public();
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&vic, Role::Viewer),
            },
        );
        let mut from_start = log.clone();
        append(
            &mut from_start,
            &alice,
            LogBody::RequireSigned { from_seq: 0 },
        );
        let a = LogState::verify(V, &anchor, &from_start).unwrap().authors();
        for seq in [0, 1, 5] {
            assert_eq!(
                a.check_update("n1", seq, "alice", b"by vic", None),
                Err(AuthorError::Unsigned),
                "position {seq}"
            );
            assert_eq!(
                a.check_snapshot("n1", seq, "alice", b"by vic", None),
                Err(AuthorError::Unsigned),
                "covering {seq}"
            );
        }
        let sig = sign_update(&alice.secret, V, "n1", b"real");
        assert_eq!(
            a.check_update("n1", 1, "alice", b"real", Some(&sig)),
            Ok(())
        );

        append(&mut log, &alice, LogBody::RequireSigned { from_seq: 5 });
        let later = LogState::verify(V, &anchor, &log).unwrap().authors();
        assert_eq!(later.check_update("n1", 5, "alice", b"old", None), Ok(()));
        assert_eq!(
            later.check_update("n1", 6, "alice", b"new", None),
            Err(AuthorError::Unsigned)
        );
    }

    #[test]
    fn content_must_come_from_someone_who_could_write_it() {
        let (alice, bob, vic, rita, eve) = (
            person("alice"),
            person("bob"),
            person("vic"),
            person("rita"),
            person("eve"),
        );
        let anchor = alice.secret.public();
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Editor),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&vic, Role::Viewer),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::Share {
                object_id: "n1".into(),
                member: member(&rita, Role::Editor),
            },
        );
        let before = LogState::verify(V, &anchor, &log).unwrap().authors();
        append(&mut log, &alice, LogBody::RequireSigned { from_seq: 10 });
        // Bob is demoted later: what he wrote as an editor stays valid.
        append(
            &mut log,
            &alice,
            LogBody::Role {
                user_id: "bob".into(),
                role: Role::Viewer,
            },
        );
        let a = LogState::verify(V, &anchor, &log).unwrap().authors();
        let upd = |p: &Person, oid: &str| {
            (
                b"ciphertext".to_vec(),
                sign_update(&p.secret, V, oid, b"ciphertext"),
            )
        };

        let (pl, sig) = upd(&bob, "n1");
        assert_eq!(a.check_update("n1", 11, "bob", &pl, Some(&sig)), Ok(()));
        assert_eq!(
            a.check_update("n1", 11, "bob", &pl, None),
            Err(AuthorError::Unsigned)
        );
        assert_eq!(
            a.check_update("n1", 9, "bob", &pl, None),
            Ok(()),
            "from before the requirement"
        );
        // Signed by Eve, but the server says Bob wrote it.
        let (pl2, forged) = upd(&eve, "n1");
        assert_eq!(
            a.check_update("n1", 11, "bob", &pl2, Some(&forged)),
            Err(AuthorError::BadSignature("bob".into()))
        );
        // A different ciphertext under Bob's signature.
        assert!(
            a.check_update("n1", 11, "bob", b"other", Some(&sig))
                .is_err()
        );
        // Vic only ever viewed; Eve was never anywhere.
        let (pl3, vsig) = upd(&vic, "n1");
        assert_eq!(
            a.check_update("n1", 11, "vic", &pl3, Some(&vsig)),
            Err(AuthorError::NotAWriter("vic".into()))
        );
        assert!(
            a.check_update("n1", 11, "eve", &pl2, Some(&forged))
                .is_err()
        );
        // Rita may edit the one note shared with her, nothing else.
        let (pl4, rsig) = upd(&rita, "n1");
        assert_eq!(a.check_update("n1", 11, "rita", &pl4, Some(&rsig)), Ok(()));
        let (pl5, rsig2) = upd(&rita, "n2");
        assert!(
            a.check_update("n2", 11, "rita", &pl5, Some(&rsig2))
                .is_err()
        );
        // Snapshots: what they cover is signed too.
        let ssig = sign_snapshot(&bob.secret, V, "n1", 12, b"state");
        assert_eq!(
            a.check_snapshot("n1", 12, "bob", b"state", Some(&ssig)),
            Ok(())
        );
        assert!(
            a.check_snapshot("n1", 99, "bob", b"state", Some(&ssig))
                .is_err(),
            "relabelled"
        );
        assert_eq!(
            a.check_snapshot("n1", 12, "bob", b"state", None),
            Err(AuthorError::Unsigned)
        );
        // Before the requirement nothing unsigned is refused.
        assert_eq!(before.check_update("n1", 11, "bob", &pl, None), Ok(()));

        // Comments: anyone who can read the note, viewers too — on the note
        // they can read, under keys the log knows.
        let (cpl, csig) = upd(&vic, "c_n1");
        assert_eq!(a.check_update("c_n1", 11, "vic", &cpl, Some(&csig)), Ok(()));
        let (rpl, rcsig) = upd(&rita, "c_n1");
        assert_eq!(
            a.check_update("c_n1", 11, "rita", &rpl, Some(&rcsig)),
            Ok(())
        );
        let (rpl2, rcsig2) = upd(&rita, "c_n2");
        assert!(
            a.check_update("c_n2", 11, "rita", &rpl2, Some(&rcsig2))
                .is_err()
        );
        let (epl, esig) = upd(&eve, "c_n1");
        assert!(
            a.check_update("c_n1", 11, "eve", &epl, Some(&esig))
                .is_err()
        );
        assert_eq!(a.comment_keys("n1", "vic"), [&vic.secret.public()]);
        assert_eq!(a.comment_keys("n1", "rita"), [&rita.secret.public()]);
        assert!(a.comment_keys("n2", "rita").is_empty());
    }

    #[test]
    fn share_rules() {
        let (alice, bob, rita) = (person("alice"), person("bob"), person("rita"));
        let anchor = alice.secret.public();
        let check = |bodies: Vec<LogBody>| {
            let (mut log, _) = created(&alice);
            append(
                &mut log,
                &alice,
                LogBody::Add {
                    member: member(&bob, Role::Editor),
                },
            );
            for b in bodies {
                append(&mut log, &alice, b);
            }
            LogState::verify(V, &anchor, &log)
        };
        let share = |p: &Person, role| LogBody::Share {
            object_id: "n1".into(),
            member: member(p, role),
        };
        assert!(
            check(vec![share(&bob, Role::Viewer)]).is_err(),
            "members have the vault"
        );
        assert!(check(vec![share(&rita, Role::Owner)]).is_err());
        assert!(
            check(vec![LogBody::Share {
                object_id: "n1".into(),
                member: LogMember::pending("rita", Role::Viewer)
            }])
            .is_err(),
            "recipients need keys"
        );
        let un = LogBody::Unshare {
            object_id: "n1".into(),
            user_id: "rita".into(),
        };
        assert!(check(vec![un.clone()]).is_err(), "not shared");
        let s = check(vec![share(&rita, Role::Viewer), share(&rita, Role::Editor)]).unwrap();
        assert_eq!(
            s.shares[&("n1".to_string(), "rita".to_string())].role,
            Role::Editor
        );
        let s = check(vec![share(&rita, Role::Viewer), un]).unwrap();
        assert!(s.shares.is_empty());
        let req = LogBody::RequireSigned { from_seq: 0 };
        assert!(check(vec![req.clone(), req]).is_err(), "once");
        // Joining the vault ends their single-note shares.
        let s = check(vec![
            share(&rita, Role::Viewer),
            LogBody::Add {
                member: member(&rita, Role::Viewer),
            },
        ])
        .unwrap();
        assert!(s.shares.is_empty());
    }

    #[test]
    fn note_grants_bind_the_key_the_person_and_the_note() {
        let (alice, mallory) = (person("alice"), person("mallory"));
        let k = VaultKey::generate();
        let sig = sign_note_grant(&alice.secret, V, "n1", "rita", 0x8000_0002, &k);
        let ok = |owner: &Person, o: &str, u: &str, e: u32, key: &VaultKey| {
            verify_note_grant(&owner.secret.public(), None, V, o, u, e, key, &sig, None)
        };
        assert!(ok(&alice, "n1", "rita", 0x8000_0002, &k));
        assert!(
            !ok(&alice, "n1", "rita", 0x8000_0002, &VaultKey::generate()),
            "another key"
        );
        assert!(!ok(&alice, "n2", "rita", 0x8000_0002, &k));
        assert!(!ok(&alice, "n1", "eve", 0x8000_0002, &k));
        assert!(!ok(&alice, "n1", "rita", 0x8000_0003, &k));
        assert!(
            !ok(&mallory, "n1", "rita", 0x8000_0002, &k),
            "not by the owner"
        );
    }

    /// A grant with both halves (#79): checked with the owner's ML-DSA key
    /// where the proof gives it, then both are needed; where it doesn't,
    /// Ed25519 alone, as before.
    #[test]
    fn note_grants_need_both_halves_where_the_owners_keys_are_known() {
        let (alice, mallory) = (person("alice"), person("mallory"));
        let k = VaultKey::generate();
        let e = 0x8000_0002;
        let both = sign_note_grant_hybrid(&alice.secret, V, "n1", "rita", e, &k);
        let ed = sign_note_grant(&alice.secret, V, "n1", "rita", e, &k);
        let ml_dsa = alice.secret.pq_public().ml_dsa_public;
        let ok = |ml: Option<&[u8]>, sig: &[u8], pq: Option<&[u8]>| {
            verify_note_grant(&alice.secret.public(), ml, V, "n1", "rita", e, &k, sig, pq)
        };
        assert!(ok(Some(&ml_dsa), &both.signature, Some(&both.pq_signature)));
        assert!(
            !ok(Some(&ml_dsa), &ed, None),
            "Ed25519 alone, the keys known"
        );
        assert!(ok(None, &ed, None), "the keys unknown: as before");
        assert!(ok(None, &both.signature, Some(&both.pq_signature)));
        let theirs = sign_note_grant_hybrid(&mallory.secret, V, "n1", "rita", e, &k);
        assert!(!ok(
            Some(&ml_dsa),
            &both.signature,
            Some(&theirs.pq_signature)
        ));
        let other = sign_note_grant_hybrid(&alice.secret, V, "n1", "eve", e, &k);
        assert!(!ok(
            Some(&ml_dsa),
            &both.signature,
            Some(&other.pq_signature)
        ));
    }

    #[test]
    fn entries_survive_json() {
        let (alice, bob) = (person("alice"), person("bob"));
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Editor),
            },
        );
        append(
            &mut log,
            &alice,
            LogBody::MakeOwner {
                user_id: "bob".into(),
            },
        );
        let j = serde_json::to_string(&log).unwrap();
        assert!(j.contains(r#""kind":"make_owner""#), "{j}");
        let back: Vec<LogEntry> = serde_json::from_str(&j).unwrap();
        assert_eq!(back, log);
        assert!(LogState::verify(V, &alice.secret.public(), &back).is_ok());
    }

    // ------------------------------------------------ post-quantum keys (#79)

    /// A log written by release 1.2.0, before post-quantum keys: it must
    /// read, verify and hash exactly as it did, and write back unchanged.
    #[test]
    fn a_log_from_before_post_quantum_keys_verifies_byte_for_byte() {
        let json = include_str!("../tests/fixtures/member-log-1.2.0.json");
        let log: Vec<LogEntry> = serde_json::from_str(json).unwrap();
        let hex = |b: &[u8]| data_encoding::HEXLOWER.encode(b);
        let (creator_id, key) = creator(&log).unwrap();
        assert_eq!(creator_id, "alice");
        let s = LogState::verify("vault-fixture", &key, &log).unwrap();
        assert_eq!(
            hex(&s.head_hash),
            "5cc34e8ae13aed97f0b4f2606b625f1a7ae680f546fb0579dc285286d7dfc9af"
        );
        assert_eq!(
            hex(&log[0].hash()),
            "b44c6ea2efc1f2061c5043688d1aa070ac94c2a60e61f0b20e0cb6416dd252ca"
        );
        assert_eq!(serde_json::to_string_pretty(&log).unwrap() + "\n", json);
        assert!(log.iter().all(|e| e.pq_signature.is_none()));
        assert!(s.members.values().all(|m| m.pq.is_none()));
        // An owner proof from it still checks out.
        let proof = owner_proof(&log, "bob");
        assert!(check_owner_proof("vault-fixture", Some("alice"), &proof, "bob").is_ok());
        // And it goes on with post-quantum keys: Bob, its owner now
        // (`secret(0x50)` in the fixture's maker), writes down his own.
        let mut b = vec![1u8];
        b.extend_from_slice(&[0x50; 32]);
        b.extend_from_slice(&[0x51; 32]);
        b.extend_from_slice(&[0x52; 32]);
        let bob = AccountSecret::from_bytes(&b).unwrap();
        let mut s = s;
        let own = LogEntry::sign_hybrid(
            &bob,
            "bob",
            "vault-fixture",
            log.last(),
            LogBody::PqKeys {
                member: LogMember::new("bob", Role::Owner, &bob.public())
                    .with_pq(Some(bob.pq_public())),
            },
            3,
        );
        s.apply(&own).unwrap();
        let next = LogEntry::sign(
            &bob,
            "bob",
            "vault-fixture",
            Some(&own),
            LogBody::RequireSigned { from_seq: 1 },
            4,
        );
        assert_eq!(s.clone().apply(&next), Err(LogError::BadSignature(14)));
    }

    fn with_pq(p: &Person, role: Role) -> LogMember {
        member(p, role).with_pq(Some(p.secret.pq_public()))
    }

    /// A vault made with post-quantum keys: `Create` carries the creator's,
    /// signed with both halves.
    fn created_pq(owner: &Person) -> Vec<LogEntry> {
        vec![LogEntry::sign_hybrid(
            &owner.secret,
            &owner.id,
            V,
            None,
            LogBody::Create {
                owner: with_pq(owner, Role::Owner),
                key_commit: key_commitment(V, 1, &VaultKey::generate()),
            },
            1,
        )]
    }

    fn append_pq(log: &mut Vec<LogEntry>, by: &Person, body: LogBody) {
        let e = LogEntry::sign_hybrid(&by.secret, &by.id, V, log.last(), body, 2);
        log.push(e);
    }

    /// A vault from before #79: a checkpoint, with Ed25519 alone.
    fn checkpointed(owner: &Person, others: &[(&Person, Role)]) -> Vec<LogEntry> {
        let mut members = vec![member(owner, Role::Owner)];
        members.extend(others.iter().map(|(p, r)| member(p, r.clone())));
        vec![LogEntry::sign(
            &owner.secret,
            &owner.id,
            V,
            None,
            LogBody::Checkpoint {
                members,
                epoch: 1,
                key_commit: key_commitment(V, 1, &VaultKey::generate()),
            },
            1,
        )]
    }

    fn pq_keys(p: &Person, role: Role) -> LogBody {
        LogBody::PqKeys {
            member: with_pq(p, role),
        }
    }

    #[test]
    fn hybrid_signatures_need_both_halves_where_the_key_is_known() {
        let a = AccountSecret::generate();
        let pq = a.pq_public();
        let sig = a.sign_hybrid(b"statement");
        let check = |ml_dsa: Option<&[u8]>, sig: &[u8], pq_sig: Option<&[u8]>| {
            keys::verify_hybrid(&a.public(), ml_dsa, b"statement", sig, pq_sig)
        };
        let ml_dsa = Some(pq.ml_dsa_public.as_slice());
        assert!(check(ml_dsa, &sig.signature, Some(&sig.pq_signature)).is_ok());
        // Known key: the second half is required, and must be theirs.
        assert!(check(ml_dsa, &sig.signature, None).is_err());
        let other = AccountSecret::generate().sign_hybrid(b"statement");
        assert!(check(ml_dsa, &sig.signature, Some(&other.pq_signature)).is_err());
        let mut bad = sig.pq_signature.clone();
        bad[7] ^= 1;
        assert!(check(ml_dsa, &sig.signature, Some(&bad)).is_err());
        // Each half on its own counts for nothing.
        assert!(check(ml_dsa, &other.signature, Some(&sig.pq_signature)).is_err());
        // Unknown key: Ed25519 alone, as before.
        assert!(check(None, &sig.signature, None).is_ok());
        assert!(check(None, &other.signature, None).is_err());
        // Over another statement, neither.
        assert!(
            keys::verify_hybrid(
                &a.public(),
                ml_dsa,
                b"statemenT",
                &sig.signature,
                Some(&sig.pq_signature)
            )
            .is_err()
        );
    }

    #[test]
    fn a_vault_made_with_post_quantum_keys_signs_with_both_halves() {
        let (alice, bob, carol) = (person("alice"), person("bob"), person("carol"));
        let anchor = alice.secret.public();
        let mut log = created_pq(&alice);
        append_pq(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
        append_pq(
            &mut log,
            &alice,
            LogBody::Add {
                member: with_pq(&bob, Role::Editor),
            },
        );
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert_eq!(s.pq("alice"), Some(&alice.secret.pq_public()));
        assert_eq!(s.pq("bob"), Some(&bob.secret.pq_public()));
        let add_carol = LogBody::Add {
            member: with_pq(&carol, Role::Viewer),
        };
        assert!(s.signs_hybrid("alice", &add_carol));

        // Ed25519 alone, once the log has the signer's keys: refused.
        let mut ed_only = log.clone();
        append(&mut ed_only, &alice, add_carol.clone());
        assert_eq!(
            LogState::verify(V, &anchor, &ed_only).err(),
            Some(LogError::BadSignature(3))
        );
        // The second half by another key, or taken off: refused.
        let mut other = log.clone();
        append_pq(&mut other, &alice, add_carol.clone());
        let mut ok = other.clone();
        LogState::verify(V, &anchor, &ok).unwrap();
        let mallory = person("mallory");
        other[3].pq_signature = Some(crypto::ml_dsa_sign(
            &mallory.secret.ml_dsa_seed().0,
            &other[3].statement(V),
        ));
        assert_eq!(
            LogState::verify(V, &anchor, &other).err(),
            Some(LogError::BadSignature(3))
        );
        ok[3].pq_signature = None;
        assert!(LogState::verify(V, &anchor, &ok).is_err());
        // The first entry too: `Create` with keys, Ed25519 alone.
        let mut first = created_pq(&alice);
        first[0].pq_signature = None;
        assert!(LogState::verify(V, &anchor, &first).is_err());
        // Signed by another ML-DSA key than the one it gives (rule 2).
        let mut first = created_pq(&alice);
        first[0].pq_signature = Some(crypto::ml_dsa_sign(
            &mallory.secret.ml_dsa_seed().0,
            &first[0].statement(V),
        ));
        assert_eq!(
            LogState::verify(V, &anchor, &first).err(),
            Some(LogError::BadSignature(0))
        );
        // The second half is covered by the hash: changed, the next entry
        // no longer continues the log.
        let mut swapped = log.clone();
        let again = LogEntry::sign_hybrid(
            &alice.secret,
            "alice",
            V,
            Some(&log[0]),
            LogBody::RequireSigned { from_seq: 0 },
            2,
        );
        assert_ne!(again.pq_signature, swapped[1].pq_signature);
        swapped[1] = again;
        assert_eq!(
            LogState::verify(V, &anchor, &swapped).err(),
            Some(LogError::Fork(2))
        );
        // A member with keys leaves with both halves too.
        let mut left = log.clone();
        append(
            &mut left,
            &bob,
            LogBody::Leave {
                user_id: "bob".into(),
            },
        );
        assert!(LogState::verify(V, &anchor, &left).is_err());
        let mut left = log.clone();
        append_pq(
            &mut left,
            &bob,
            LogBody::Leave {
                user_id: "bob".into(),
            },
        );
        assert!(LogState::verify(V, &anchor, &left).is_ok());
        // And entries survive JSON, keys and second halves included.
        let back: Vec<LogEntry> =
            serde_json::from_str(&serde_json::to_string(&log).unwrap()).unwrap();
        assert_eq!(back, log);
    }

    /// Rule 5: a second half from someone without keys in the log is
    /// refused, not ignored; so a vault from before starts as before.
    #[test]
    fn a_second_half_without_keys_in_the_log_is_refused() {
        let alice = person("alice");
        let anchor = alice.secret.public();
        // Plain `Create`, signed with both halves.
        let e = LogEntry::sign_hybrid(
            &alice.secret,
            "alice",
            V,
            None,
            LogBody::Create {
                owner: member(&alice, Role::Owner),
                key_commit: key_commitment(V, 1, &VaultKey::generate()),
            },
            1,
        );
        assert!(matches!(
            LogState::verify(V, &anchor, &[e]),
            Err(LogError::Invalid(0, _))
        ));
        let mut log = checkpointed(&alice, &[]);
        let mut hybrid = log.clone();
        append_pq(&mut hybrid, &alice, LogBody::RequireSigned { from_seq: 0 });
        assert!(matches!(
            LogState::verify(V, &anchor, &hybrid),
            Err(LogError::Invalid(1, _))
        ));
        append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert!(!s.signs_hybrid("alice", &LogBody::RequireSigned { from_seq: 1 }));
        // A checkpoint never carries keys, nor a second half.
        let with_keys = LogEntry::sign(
            &alice.secret,
            "alice",
            V,
            None,
            LogBody::Checkpoint {
                members: vec![with_pq(&alice, Role::Owner)],
                epoch: 1,
                key_commit: key_commitment(V, 1, &VaultKey::generate()),
            },
            1,
        );
        assert!(LogState::verify(V, &anchor, std::slice::from_ref(&with_keys)).is_err());
        let mut both = with_keys;
        if let LogBody::Checkpoint { members, .. } = &mut both.body {
            members[0].pq = None;
        }
        let both = LogEntry::sign_hybrid(&alice.secret, "alice", V, None, both.body, 1);
        assert!(LogState::verify(V, &anchor, &[both]).is_err());
    }

    /// A vault from before #79: its owner's app writes down their own keys
    /// (rule 2), then everyone's; from each person's entry on, what they
    /// sign needs both halves.
    #[test]
    fn pq_keys_bring_a_vault_from_before_over() {
        let (alice, bob, dave, rita) = (
            person("alice"),
            person("bob"),
            person("dave"),
            person("rita"),
        );
        let anchor = alice.secret.public();
        let mut log = checkpointed(&alice, &[(&bob, Role::Editor), (&dave, Role::Viewer)]);
        append(
            &mut log,
            &alice,
            LogBody::MakeOwner {
                user_id: "bob".into(),
            },
        );
        append(
            &mut log,
            &bob,
            LogBody::Share {
                object_id: "n1".into(),
                member: member(&rita, Role::Editor),
            },
        );
        append(
            &mut log,
            &bob,
            LogBody::Share {
                object_id: "n2".into(),
                member: member(&rita, Role::Viewer),
            },
        );
        LogState::verify(V, &anchor, &log).unwrap();

        // Her own keys, with Ed25519 alone or by another key: refused.
        let mut own = log.clone();
        append(&mut own, &alice, pq_keys(&alice, Role::Owner));
        assert!(LogState::verify(V, &anchor, &own).is_err());
        let mut own = log.clone();
        let mut body = pq_keys(&alice, Role::Owner);
        if let LogBody::PqKeys { member } = &mut body {
            member.pq = Some(person("mallory").secret.pq_public());
        }
        append_pq(&mut own, &alice, body);
        assert_eq!(
            LogState::verify(V, &anchor, &own).err(),
            Some(LogError::BadSignature(4))
        );
        // As it's done.
        append_pq(&mut log, &alice, pq_keys(&alice, Role::Owner));
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert_eq!(s.pq("alice"), Some(&alice.secret.pq_public()));
        assert!(s.signs_hybrid("alice", &LogBody::RequireSigned { from_seq: 0 }));
        // Bob has none yet: his entries are as before, until his.
        assert!(!s.signs_hybrid("bob", &LogBody::RequireSigned { from_seq: 0 }));
        let mut by_bob = log.clone();
        append(&mut by_bob, &bob, LogBody::RequireSigned { from_seq: 0 });
        assert!(LogState::verify(V, &anchor, &by_bob).is_ok());
        // Alice writes down Bob's, Dave's and Rita's (on both of her notes).
        append_pq(&mut log, &alice, pq_keys(&bob, Role::Owner));
        append_pq(&mut log, &alice, pq_keys(&dave, Role::Viewer));
        append_pq(&mut log, &alice, pq_keys(&rita, Role::Viewer));
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert_eq!(s.pq("bob"), Some(&bob.secret.pq_public()));
        assert_eq!(s.pq("dave"), Some(&dave.secret.pq_public()));
        for n in ["n1", "n2"] {
            let shared = &s.shares[&(n.to_string(), "rita".to_string())];
            assert_eq!(shared.pq, Some(rita.secret.pq_public()), "{n}");
        }
        // Now Bob's need both halves.
        let mut by_bob = log.clone();
        append(&mut by_bob, &bob, LogBody::RequireSigned { from_seq: 0 });
        assert!(LogState::verify(V, &anchor, &by_bob).is_err());
        let mut by_bob = log.clone();
        append_pq(&mut by_bob, &bob, LogBody::RequireSigned { from_seq: 0 });
        assert!(LogState::verify(V, &anchor, &by_bob).is_ok());

        let refused = |body: LogBody| {
            let mut l = log.clone();
            append_pq(&mut l, &alice, body);
            LogState::verify(V, &anchor, &l).is_err()
        };
        // A second time, the same keys or others.
        assert!(refused(pq_keys(&dave, Role::Viewer)), "a second pq_keys");
        let mut other = pq_keys(&dave, Role::Viewer);
        if let LogBody::PqKeys { member } = &mut other {
            member.pq = Some(person("x").secret.pq_public());
        }
        assert!(refused(other));
        // Not as the log has them: another account key, nobody it has, no
        // keys at all, keys without an account key, malformed keys.
        let carol = person("carol");
        let dave2 = Person {
            id: "dave".into(),
            secret: AccountSecret::generate(),
        };
        let mut fresh = checkpointed(&alice, &[(&dave, Role::Viewer)]);
        append(
            &mut fresh,
            &alice,
            LogBody::Share {
                object_id: "n1".into(),
                member: member(&rita, Role::Editor),
            },
        );
        append_pq(&mut fresh, &alice, pq_keys(&alice, Role::Owner));
        let refused_in_fresh = |body: LogBody| {
            let mut l = fresh.clone();
            append_pq(&mut l, &alice, body);
            LogState::verify(V, &anchor, &l).is_err()
        };
        assert!(!refused_in_fresh(pq_keys(&dave, Role::Viewer)));
        assert!(refused_in_fresh(pq_keys(&dave, Role::Editor)), "a role");
        assert!(refused_in_fresh(pq_keys(&rita, Role::Viewer)), "a role");
        assert!(!refused_in_fresh(pq_keys(&rita, Role::Editor)));
        assert!(refused_in_fresh(pq_keys(&dave2, Role::Viewer)), "a key");
        assert!(refused_in_fresh(pq_keys(&carol, Role::Viewer)), "nobody");
        assert!(refused_in_fresh(LogBody::PqKeys {
            member: member(&dave, Role::Viewer)
        }));
        assert!(refused_in_fresh(LogBody::PqKeys {
            member: LogMember::pending("dave", Role::Viewer).with_pq(Some(dave.secret.pq_public()))
        }));
        let malformed = AccountPq {
            ml_dsa_public: vec![0; 5],
            ..dave.secret.pq_public()
        };
        assert!(refused_in_fresh(LogBody::PqKeys {
            member: member(&dave, Role::Viewer).with_pq(Some(malformed))
        }));
        let other_suite = AccountPq {
            kem_suite: 0x0050,
            ..dave.secret.pq_public()
        };
        assert!(refused_in_fresh(LogBody::PqKeys {
            member: member(&dave, Role::Viewer).with_pq(Some(other_suite))
        }));
    }

    /// Rules 3 and 4: keys never change nor go, and once every owner has
    /// keys, every new owner has them too.
    #[test]
    fn keys_never_change_and_owners_keep_them() {
        let (alice, bob, carol) = (person("alice"), person("bob"), person("carol"));
        let anchor = alice.secret.public();
        let mut log = created_pq(&alice);
        append_pq(
            &mut log,
            &alice,
            LogBody::Add {
                member: with_pq(&bob, Role::Editor),
            },
        );
        append_pq(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&carol, Role::Editor),
            },
        );
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert_eq!(s.pq("carol"), None);
        let refused = |log: &[LogEntry], body: LogBody| {
            let mut l = log.to_vec();
            append_pq(&mut l, &alice, body);
            LogState::verify(V, &anchor, &l).is_err()
        };
        // Rule 4: Carol, without keys, can't be made an owner by Alice.
        let make_carol = LogBody::MakeOwner {
            user_id: "carol".into(),
        };
        assert!(refused(&log, make_carol.clone()));
        let mut with_carols = log.clone();
        append_pq(&mut with_carols, &alice, pq_keys(&carol, Role::Editor));
        assert!(!refused(&with_carols, make_carol));
        // Rule 3: Bob removed, then back with other keys, or none.
        let mut gone = log.clone();
        append_pq(
            &mut gone,
            &alice,
            LogBody::Remove {
                user_id: "bob".into(),
            },
        );
        let mut changed = with_pq(&bob, Role::Viewer);
        changed.pq = Some(person("x").secret.pq_public());
        assert!(refused(&gone, LogBody::Add { member: changed }));
        assert!(refused(
            &gone,
            LogBody::Add {
                member: member(&bob, Role::Viewer)
            }
        ));
        assert!(!refused(
            &gone,
            LogBody::Add {
                member: with_pq(&bob, Role::Viewer)
            }
        ));
        // A new account key comes with its own post-quantum keys, never
        // without.
        let bob2 = Person {
            id: "bob".into(),
            secret: AccountSecret::generate(),
        };
        assert!(refused(
            &log,
            LogBody::Rekey {
                member: member(&bob2, Role::Editor)
            }
        ));
        assert!(!refused(
            &log,
            LogBody::Rekey {
                member: with_pq(&bob2, Role::Editor)
            }
        ));
        // In a vault from before, an owner without keys still makes owners
        // as before.
        let mut old = checkpointed(&alice, &[(&carol, Role::Editor)]);
        append(
            &mut old,
            &alice,
            LogBody::MakeOwner {
                user_id: "carol".into(),
            },
        );
        assert!(LogState::verify(V, &anchor, &old).is_ok());
    }

    /// Someone a note was shared with (their keys written down) who becomes
    /// a member keeps their keys: the entry that adds them carries them.
    #[test]
    fn someone_a_note_was_shared_with_keeps_their_keys_as_a_member() {
        let (alice, rita) = (person("alice"), person("rita"));
        let anchor = alice.secret.public();
        let mut log = created_pq(&alice);
        append_pq(
            &mut log,
            &alice,
            LogBody::Share {
                object_id: "n1".into(),
                member: member(&rita, Role::Viewer),
            },
        );
        append_pq(&mut log, &alice, pq_keys(&rita, Role::Viewer));
        // Shared another note: with them.
        let mut other = log.clone();
        append_pq(
            &mut other,
            &alice,
            LogBody::Share {
                object_id: "n2".into(),
                member: member(&rita, Role::Editor),
            },
        );
        assert!(LogState::verify(V, &anchor, &other).is_err());
        let mut without = log.clone();
        append_pq(
            &mut without,
            &alice,
            LogBody::Add {
                member: member(&rita, Role::Viewer),
            },
        );
        assert!(LogState::verify(V, &anchor, &without).is_err());
        append_pq(
            &mut log,
            &alice,
            LogBody::Add {
                member: with_pq(&rita, Role::Viewer),
            },
        );
        let s = LogState::verify(V, &anchor, &log).unwrap();
        assert_eq!(s.pq("rita"), Some(&rita.secret.pq_public()));
        assert!(s.shares.is_empty());
    }

    /// People a single note is shared with: the proof carries the keys of
    /// the owners on the way, and their entries are checked with them.
    #[test]
    fn an_owner_proof_carries_the_owners_keys() {
        let (alice, bob, carol, dave) = (
            person("alice"),
            person("bob"),
            person("carol"),
            person("dave"),
        );
        // A vault from before: keys in `PqKeys` entries.
        let mut log = checkpointed(&alice, &[(&bob, Role::Editor), (&dave, Role::Editor)]);
        append_pq(&mut log, &alice, pq_keys(&alice, Role::Owner));
        append_pq(&mut log, &alice, pq_keys(&dave, Role::Editor));
        append_pq(&mut log, &alice, pq_keys(&bob, Role::Editor));
        append_pq(
            &mut log,
            &alice,
            LogBody::MakeOwner {
                user_id: "bob".into(),
            },
        );
        append_pq(
            &mut log,
            &bob,
            LogBody::Add {
                member: with_pq(&carol, Role::Editor),
            },
        );
        append_pq(
            &mut log,
            &bob,
            LogBody::MakeOwner {
                user_id: "carol".into(),
            },
        );
        LogState::verify(V, &alice.secret.public(), &log).unwrap();
        let proof = owner_proof(&log, "carol");
        let seqs: Vec<u64> = proof.iter().map(|e| e.seq).collect();
        // Not Dave's keys: he's no owner on the way.
        assert_eq!(seqs, vec![0, 1, 3, 4, 5, 6]);
        let ok = check_owner_proof(V, Some("alice"), &proof, "carol").unwrap();
        assert_eq!(ok.pq, Some(carol.secret.pq_public()));
        let ok = check_owner_proof(V, Some("alice"), &owner_proof(&log, "bob"), "bob").unwrap();
        assert_eq!(ok.pq, Some(bob.secret.pq_public()));
        // A second half taken off where the proof gives the keys: refused.
        let mut stripped = proof.clone();
        stripped[4].pq_signature = None;
        assert!(check_owner_proof(V, Some("alice"), &stripped, "carol").is_err());
        // A `PqKeys` for someone with another key than the proof pinned.
        let mut forged = proof.clone();
        if let LogBody::PqKeys { member } = &mut forged[2].body {
            member.enc_public = vec![9; 32];
        }
        assert!(check_owner_proof(V, Some("alice"), &forged, "carol").is_err());

        // What a vault from before can't stop: the `PqKeys` entries left
        // out, and the second halves taken off with them, the proof passes
        // without keys (docs/security.md).
        let mut short: Vec<LogEntry> = proof
            .iter()
            .filter(|e| !matches!(e.body, LogBody::PqKeys { .. }))
            .cloned()
            .collect();
        for e in &mut short {
            e.pq_signature = None;
        }
        let ok = check_owner_proof(V, Some("alice"), &short, "carol");
        // Carol's own keys are in the entry that added her: her
        // signatures then still need both halves; Bob's no longer show.
        assert_eq!(ok.unwrap().pq, Some(carol.secret.pq_public()));

        // A vault made with keys: they're in the entries that make
        // someone a member and an owner, which a proof can't leave out.
        let mut log = created_pq(&alice);
        append_pq(
            &mut log,
            &alice,
            LogBody::Add {
                member: with_pq(&bob, Role::Editor),
            },
        );
        append_pq(
            &mut log,
            &alice,
            LogBody::MakeOwner {
                user_id: "bob".into(),
            },
        );
        append_pq(
            &mut log,
            &bob,
            LogBody::Add {
                member: with_pq(&carol, Role::Editor),
            },
        );
        append_pq(
            &mut log,
            &bob,
            LogBody::MakeOwner {
                user_id: "carol".into(),
            },
        );
        let proof = owner_proof(&log, "carol");
        assert_eq!(proof.len(), 5);
        assert!(check_owner_proof(V, Some("alice"), &proof, "carol").is_ok());
        let mut stripped = proof.clone();
        for e in &mut stripped {
            e.pq_signature = None;
        }
        assert!(check_owner_proof(V, Some("alice"), &stripped, "carol").is_err());
    }

    /// Apps check the keys a log gives people against their own and their
    /// pins, as they do account keys; they pin whoever is new, and nothing
    /// from a log they refuse.
    #[test]
    fn post_quantum_keys_in_a_log_are_checked_against_pins() {
        let (alice, bob, rita) = (person("alice"), person("bob"), person("rita"));
        let anchor = alice.secret.public();
        let mut log = created_pq(&alice);
        append_pq(
            &mut log,
            &alice,
            LogBody::Add {
                member: with_pq(&bob, Role::Editor),
            },
        );
        append_pq(
            &mut log,
            &alice,
            LogBody::Share {
                object_id: "n1".into(),
                member: with_pq(&rita, Role::Viewer),
            },
        );
        let s = LogState::verify(V, &anchor, &log).unwrap();
        let mut listed: Vec<&str> = s.pq_listed().map(|(u, _)| u).collect();
        listed.sort();
        assert_eq!(listed, vec!["alice", "bob", "rita"]);
        let fp = |p: &Person| p.secret.public().fingerprint();
        let account_pins = BTreeMap::from([
            ("alice".to_string(), fp(&alice)),
            ("rita".to_string(), fp(&rita)),
        ]);
        // Bob's app: its own keys match, Alice and Rita are pinned.
        let bob_pq = bob.secret.pq_public();
        let me = ("bob", &bob.secret.public(), &bob_pq);
        let mut pins = BTreeMap::new();
        assert_eq!(
            check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
            Ok(true)
        );
        assert_eq!(pins.len(), 2);
        assert!(!pins.contains_key("bob"));
        assert_eq!(
            check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
            Ok(false)
        );
        // Nobody's account key pinned: checked where pinned, nothing new.
        let mut none = BTreeMap::new();
        assert_eq!(
            check_pq_pins(s.pq_bindings(), me, &BTreeMap::new(), &mut none),
            Ok(false)
        );
        // An app whose own keys the log doesn't give: refused.
        let other = person("bob").secret.pq_public();
        let mut fresh = BTreeMap::new();
        assert_eq!(
            check_pq_pins(
                s.pq_bindings(),
                ("bob", &bob.secret.public(), &other),
                &account_pins,
                &mut fresh
            ),
            Err("bob".to_string())
        );
        assert!(fresh.is_empty(), "nothing pinned from a log refused");
        // Pinned otherwise: refused like a changed key.
        let mut pins = BTreeMap::from([("rita".to_string(), other.pin())]);
        assert_eq!(
            check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
            Err("rita".to_string())
        );
        assert_eq!(pins.len(), 1);
        // Keys that came with another account key than pinned are the
        // account key's own check (an account reset).
        let rita2 = Person {
            id: "rita".into(),
            secret: AccountSecret::generate(),
        };
        let reset = BTreeMap::from([("rita".to_string(), fp(&rita2))]);
        let mut pins = BTreeMap::from([("rita".to_string(), rita2.secret.pq_public().pin())]);
        assert_eq!(
            check_pq_pins(s.pq_bindings(), me, &reset, &mut pins),
            Ok(false)
        );

        // Someone gone since is checked too: Alice, who made the vault,
        // removed by Bob, whom she made an owner.
        let mut gone = log.clone();
        append_pq(
            &mut gone,
            &alice,
            LogBody::MakeOwner {
                user_id: "bob".into(),
            },
        );
        append_pq(
            &mut gone,
            &bob,
            LogBody::Remove {
                user_id: "alice".into(),
            },
        );
        let s = LogState::verify(V, &anchor, &gone).unwrap();
        assert!(s.pq_listed().all(|(u, _)| u != "alice"));
        let mut pins = BTreeMap::from([("alice".to_string(), other.pin())]);
        assert_eq!(
            check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
            Err("alice".to_string())
        );
        // In an owner proof too: the root's keys, not only the signer's.
        let proof = owner_proof(&gone, "bob");
        let proven = check_owner_proof(V, Some("alice"), &proof, "bob").unwrap();
        let carol = person("carol");
        let mut pins = BTreeMap::from([("alice".to_string(), other.pin())]);
        assert_eq!(
            check_pq_pins(
                proven.pq_bindings(),
                ("carol", &carol.secret.public(), &carol.secret.pq_public()),
                &account_pins,
                &mut pins
            ),
            Err("alice".to_string())
        );
    }
}
