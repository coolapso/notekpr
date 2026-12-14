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
mod tests;
