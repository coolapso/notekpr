//! The vault membership log on the client side (R3): verifying what the
//! server hands out, signing the next entry, and deciding whom to trust.
//!
//! The rules every client applies:
//! * The log is verified against the owner's key (our own, or the one pinned
//!   for the owner); a log that doesn't verify, or that no longer contains
//!   the head we verified before, is a security error, not a sync problem.
//! * Vault keys are checked against the owner's commitments; a key the owner
//!   never committed to is not used.
//! * The owner wraps vault keys only for members the log vouches for (role
//!   and pinned account key); the server's member list alone is not enough.

use notekpr_core::keys::{AccountPq, AccountPublic, AccountSecret, VaultKeyring};
use notekpr_core::memberlog::{
    self, Authors, KeyCheckError, LogBody, LogEntry, LogError, LogMember, LogState, key_commitment,
};
use notekpr_core::protocol::{
    CreateSnapshotRequest, GrantSignature, KeyEnvelope, MemberInfo, ObjectKeyUpdate,
    ObjectShareInfo, PushUpdate, Role,
};
use std::collections::BTreeMap;

pub use notekpr_core::memberlog::{LogHead, LogHeads};

/// Note where a verified log stands (`MemberLog::head`), unless a further
/// head is known already. Returns whether `heads` changed.
pub fn note_head(heads: &mut LogHeads, vault_id: &str, head: Option<(u64, Vec<u8>)>) -> bool {
    let Some((seq, hash)) = head else {
        return false;
    };
    if heads.get(vault_id).is_some_and(|h| h.seq >= seq) {
        return false;
    }
    heads.insert(vault_id.to_string(), LogHead { seq, hash });
    true
}

/// Join heads saved on another device: the further one of each vault.
pub fn merge_heads(theirs: &mut LogHeads, mine: &LogHeads) {
    for (v, h) in mine {
        note_head(theirs, v, Some((h.seq, h.hash.clone())));
    }
}

/// Keep what this device trusts when a synced copy of the person's
/// settings comes in (`theirs`): pins (user → key fingerprint) or vault
/// roots (vault → who started its log). The server can't make up a copy,
/// but it can hand out an older one, and once one of our apps saves that
/// again its counter is the newest. So a synced copy never drops what we
/// have, nor changes it (ours is kept: a key accepted as changed elsewhere
/// is asked about again here). `true`: the copy lacked some (save it again).
pub fn keep_known(theirs: &mut BTreeMap<String, String>, mine: &BTreeMap<String, String>) -> bool {
    let mut lacked = false;
    for (k, v) in mine {
        match theirs.get(k) {
            Some(t) if t == v => {}
            Some(_) => {
                theirs.insert(k.clone(), v.clone());
            }
            None => {
                theirs.insert(k.clone(), v.clone());
                lacked = true;
            }
        }
    }
    lacked
}

/// [`keep_known`] for log heads: a synced copy never takes one back, and at
/// the same position, ours stays (another one there is a fork the vault's
/// check then refuses). `true`: the copy lacked some.
pub fn keep_heads(theirs: &mut LogHeads, mine: &LogHeads) -> bool {
    let mut lacked = false;
    for (v, h) in mine {
        match theirs.get(v) {
            Some(t) if t.seq > h.seq || t == h => {}
            Some(t) if t.seq == h.seq => {
                theirs.insert(v.clone(), h.clone());
            }
            _ => {
                theirs.insert(v.clone(), h.clone());
                lacked = true;
            }
        }
    }
    lacked
}

/// A vault's verified membership log (or the lack of one: vaults from
/// before the log until their owner signs a checkpoint).
#[derive(Clone, Debug, Default)]
pub struct MemberLog {
    pub entries: Vec<LogEntry>,
    pub state: Option<LogState>,
}

impl MemberLog {
    /// Verify a complete log as fetched from the server. `seen` is the head
    /// verified earlier on this device (`seq`, hash): the log must still
    /// contain it, so a server can't roll the log back or swap its history.
    pub fn verify(
        vault_id: &str,
        owner_key: &AccountPublic,
        entries: Vec<LogEntry>,
        seen: Option<(u64, &[u8])>,
    ) -> Result<MemberLog, LogError> {
        if entries.is_empty() {
            return match seen {
                Some((seq, _)) => Err(LogError::Fork(seq)),
                None => Ok(MemberLog::default()),
            };
        }
        let state = LogState::verify(vault_id, owner_key, &entries)?;
        if let Some((seq, hash)) = seen {
            let ok = entries
                .get(seq as usize)
                .is_some_and(|e| e.seq == seq && e.hash().as_slice() == hash);
            if !ok {
                return Err(LogError::Fork(seq));
            }
        }
        Ok(MemberLog {
            entries,
            state: Some(state),
        })
    }

    pub fn has_log(&self) -> bool {
        self.state.is_some()
    }

    /// Check that the log still contains `head`, where it stood when verified
    /// before (on another device: the synced [`LogHead`]). A log without
    /// it, or no log at all, was rolled back or swapped.
    pub fn check_head(&self, head: &LogHead) -> Result<(), LogError> {
        if head.is_in(&self.entries) {
            Ok(())
        } else {
            Err(LogError::Fork(head.seq))
        }
    }

    /// `(seq, hash)` of the last verified entry, to remember.
    pub fn head(&self) -> Option<(u64, Vec<u8>)> {
        self.state
            .as_ref()
            .map(|s| (s.head_seq, s.head_hash.to_vec()))
    }

    /// Sign `body` as the next entry (`None` if the vault has no log yet and
    /// `body` doesn't start one).
    pub fn next(
        &self,
        account: &AccountSecret,
        signer: &str,
        vault_id: &str,
        body: LogBody,
        now: i64,
    ) -> Option<LogEntry> {
        let starts = matches!(body, LogBody::Create { .. } | LogBody::Checkpoint { .. });
        if self.has_log() == starts {
            return None;
        }
        let hybrid = self.signs_hybrid(signer, &body);
        Some(LogEntry::sign_as(
            account,
            signer,
            vault_id,
            self.entries.last(),
            body,
            now,
            hybrid,
        ))
    }

    /// Whether `signer` signs `body` with both halves (#79): once the log
    /// has their post-quantum keys, or when `body` gives them.
    fn signs_hybrid(&self, signer: &str, body: &LogBody) -> bool {
        match &self.state {
            Some(s) => s.signs_hybrid(signer, body),
            None => body.own_keys(signer).is_some(),
        }
    }

    /// Take `e`, an entry the server stored after the log as verified
    /// here, as its next one.
    pub fn accept(&mut self, e: LogEntry) -> Result<(), LogError> {
        match &mut self.state {
            Some(s) => s.apply(&e)?,
            None => return Err(LogError::Empty),
        }
        self.entries.push(e);
        Ok(())
    }

    /// The post-quantum keys the log has for `user_id` with this account
    /// key: keys are sealed to them with those ([`crate::pq::kem_keys`]).
    pub fn pq_of(&self, user_id: &str, account: &AccountPublic) -> Option<&AccountPq> {
        self.state.as_ref()?.pq_of(user_id, account)
    }

    /// How an entry (`add`, `share`, `rekey`) lists `user_id`: with their
    /// account key if they have one (`key`, checked), and their
    /// post-quantum keys (#79) where the log has them for that key — else,
    /// with `hybrid` (the server takes them), the ones `kem` checked for
    /// them.
    pub fn listing(
        &self,
        user_id: &str,
        role: Role,
        key: Option<&AccountPublic>,
        kem: &notekpr_core::engine::KemKeys,
        hybrid: bool,
    ) -> LogMember {
        let m = log_member(user_id, role, key);
        let Some(k) = key else { return m };
        let pq = self
            .pq_of(user_id, k)
            .or(hybrid.then(|| kem.pq(user_id)).flatten())
            .cloned();
        m.with_pq(pq)
    }

    /// Whether the log has anything of #79's (post-quantum keys, second
    /// halves): apps then send it no entry unless the server takes hybrid
    /// signatures now ([`MemberLog::sendable`]).
    pub fn has_pq(&self) -> bool {
        self.entries.iter().any(|e| e.has_pq())
    }

    /// Whether an entry for this log may go to a server that takes hybrid
    /// signatures (`server_takes_hybrid`, as `/info` says now) or not: a
    /// server that doesn't would store it without its second half, or
    /// without someone's keys, and the log would never verify again.
    pub fn sendable(&self, server_takes_hybrid: bool) -> bool {
        server_takes_hybrid || !self.has_pq()
    }

    /// Whether the log lists anyone with account keys but no post-quantum
    /// keys: an owner's app writes theirs down ([`crate::pq::pq_keys_entries`]).
    pub fn lacks_pq(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| !s.lacking_pq().is_empty())
    }

    /// Sign `body` as the entry after `prev` — signed, but not sent yet: two
    /// changes in one request, such as removing someone and the new key —
    /// or, without one, as the next entry (as [`MemberLog::next`]).
    pub fn next_after(
        &self,
        account: &AccountSecret,
        signer: &str,
        vault_id: &str,
        prev: Option<&LogEntry>,
        body: LogBody,
        now: i64,
    ) -> Option<LogEntry> {
        match prev {
            Some(p) => {
                // `p` may give us our keys (`Create`, our `PqKeys`): its
                // successor is signed with both halves then too.
                let hybrid = p.body.own_keys(signer).is_some() || self.signs_hybrid(signer, &body);
                Some(LogEntry::sign_as(
                    account,
                    signer,
                    vault_id,
                    Some(p),
                    body,
                    now,
                    hybrid,
                ))
            }
            None => self.next(account, signer, vault_id, body, now),
        }
    }

    /// Whether the server's member is who the log says (role and key; for
    /// someone without keys, that they are pending in the log too). Without
    /// a log, everyone is taken as listed (vaults from before the log).
    pub fn vouches_for(&self, m: &MemberInfo) -> bool {
        let Some(s) = &self.state else {
            return true;
        };
        let Some(logged) = s.member(&m.user.id) else {
            return false;
        };
        if logged.role != m.role {
            return false;
        }
        match (logged.public(), &m.user.account_key) {
            (Ok(None), None) => true,
            (Ok(Some(pinned)), Some(k)) => k.verify().is_ok_and(|k| k == pinned),
            _ => false,
        }
    }

    /// A member the log lists, in this role, with a different account key
    /// than they show now: they reset their account — or the server swaps
    /// keys. Their new key is pinned (`Rekey`) only once the owner verified it.
    pub fn key_changed(&self, m: &MemberInfo) -> bool {
        let Some(logged) = self.state.as_ref().and_then(|s| s.member(&m.user.id)) else {
            return false;
        };
        logged.role == m.role
            && matches!(
                (logged.public(), &m.user.account_key),
                (Ok(Some(pinned)), Some(k)) if k.verify().is_ok_and(|k| k != pinned)
            )
    }

    /// Members the log doesn't vouch for (to warn about; never give them keys).
    pub fn unvouched<'a>(&self, members: &'a [MemberInfo]) -> Vec<&'a MemberInfo> {
        members.iter().filter(|m| !self.vouches_for(m)).collect()
    }

    /// Members that now have account keys while the log has them as pending:
    /// the owner pins their keys (`Rekey`) before giving them the vault key.
    pub fn to_pin<'a>(&self, members: &'a [MemberInfo]) -> Vec<&'a MemberInfo> {
        let Some(s) = &self.state else {
            return vec![];
        };
        members
            .iter()
            .filter(|m| {
                m.user.account_key.is_some()
                    && s.member(&m.user.id)
                        .is_some_and(|l| l.role == m.role && matches!(l.public(), Ok(None)))
            })
            .collect()
    }

    /// Who may author content (for `VaultReplica::authors`).
    pub fn authors(&self) -> Option<Authors> {
        self.state.as_ref().map(|s| s.authors())
    }

    /// Whether the owner still has to require signed content (the log has
    /// started, but without `require_signed` yet).
    pub fn needs_signatures(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.signed_from.is_none())
    }

    /// Whether the log has `user_id` on `object_id` with this role and key.
    pub fn has_share(
        &self,
        object_id: &str,
        user_id: &str,
        role: &Role,
        key: &AccountPublic,
    ) -> bool {
        self.state.as_ref().is_some_and(|s| {
            s.shares
                .get(&(object_id.to_string(), user_id.to_string()))
                .is_some_and(|m| m.role == *role && m.public().ok().flatten().as_ref() == Some(key))
        })
    }

    /// Whether the server's recipient of a note is who the log says: the
    /// note shared with them in this role, with this key. Only they get its
    /// keys. Without a log, everyone is taken as listed (vaults from before
    /// the log).
    pub fn vouches_for_share(&self, object_id: &str, s: &ObjectShareInfo) -> bool {
        if self.state.is_none() {
            return true;
        }
        let Some(Ok(key)) = s.user.account_key.as_ref().map(|k| k.verify()) else {
            return false;
        };
        self.has_share(object_id, &s.user.id, &s.role, &key)
    }

    /// The role the log has `object_id` shared with `user_id` in (`None`:
    /// not shared with them; without a log, `listed`, the server's word).
    pub fn share_role(&self, object_id: &str, user_id: &str, listed: &Role) -> Option<Role> {
        let Some(s) = &self.state else {
            return Some(listed.clone());
        };
        s.shares
            .get(&(object_id.to_string(), user_id.to_string()))
            .map(|m| m.role.clone())
    }

    /// Check every vault key we hold against the owner's commitments.
    /// Epochs from before a checkpoint have none and pass.
    pub fn check_keyring(&self, ring: &VaultKeyring) -> Result<(), KeyCheckError> {
        let Some(s) = &self.state else {
            return Ok(());
        };
        for epoch in ring.epochs() {
            if let Some(k) = ring.get(epoch) {
                s.check_key(epoch, k)?;
            }
        }
        Ok(())
    }
}

/// The member entry for someone being added (keys pinned if they have any).
pub fn log_member(m_user_id: &str, role: Role, key: Option<&AccountPublic>) -> LogMember {
    match key {
        Some(k) => LogMember::new(m_user_id, role, k),
        None => LogMember::pending(m_user_id, role),
    }
}

/// The checkpoint that starts the log of an existing vault: the members as
/// the owner's client sees them (keys already checked against pins by the
/// caller), and the current epoch's key commitment.
pub fn checkpoint(
    vault_id: &str,
    ring: &VaultKeyring,
    members: &[(String, Role, Option<AccountPublic>)],
) -> Option<LogBody> {
    let (epoch, key) = ring.current()?;
    Some(LogBody::Checkpoint {
        members: members
            .iter()
            .map(|(id, role, key)| log_member(id, role.clone(), key.as_ref()))
            .collect(),
        epoch,
        key_commit: key_commitment(vault_id, epoch, key),
    })
}

/// Sign every update of planned pushes as their author.
pub fn sign_pushes(account: &AccountSecret, vault_id: &str, pushes: &mut [Vec<PushUpdate>]) {
    for u in pushes.iter_mut().flatten() {
        sign_push(account, vault_id, u);
    }
}

pub fn sign_push(account: &AccountSecret, vault_id: &str, u: &mut PushUpdate) {
    u.signature = Some(memberlog::sign_update(
        account,
        vault_id,
        &u.object_id,
        &u.payload,
    ));
}

/// Sign a snapshot as its author.
pub fn sign_snapshot(
    account: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    req: &mut CreateSnapshotRequest,
) {
    req.signature = Some(memberlog::sign_snapshot(
        account,
        vault_id,
        object_id,
        req.covers_seq,
        &req.payload,
    ));
}

/// Sign the snapshot a note key change carries, if any.
pub fn sign_key_update(
    account: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    u: &mut ObjectKeyUpdate,
) {
    if let Some(s) = &mut u.snapshot {
        sign_snapshot(account, vault_id, object_id, s);
    }
}

/// Owner: sign giving each of `envelopes` its note key (taken from `ring`,
/// the note's keyring), so the people it is shared with can check it — with
/// both halves when `hybrid` (the server takes hybrid signatures, #79).
pub fn sign_grants(
    owner: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    ring: &VaultKeyring,
    envelopes: &mut [KeyEnvelope],
    hybrid: bool,
) {
    for e in envelopes {
        if let Some(k) = ring.get(e.epoch) {
            let (sig, pq) = grant(owner, vault_id, object_id, &e.user_id, e.epoch, k, hybrid);
            e.signature = Some(sig);
            e.pq_signature = pq;
        }
    }
}

/// One grant signature, and its second half when `hybrid`.
fn grant(
    owner: &AccountSecret,
    vault_id: &str,
    object_id: &str,
    user_id: &str,
    epoch: u32,
    key: &notekpr_core::keys::VaultKey,
    hybrid: bool,
) -> (Vec<u8>, Option<Vec<u8>>) {
    if hybrid {
        let s = memberlog::sign_note_grant_hybrid(owner, vault_id, object_id, user_id, epoch, key);
        (s.signature, Some(s.pq_signature))
    } else {
        let s = memberlog::sign_note_grant(owner, vault_id, object_id, user_id, epoch, key);
        (s, None)
    }
}

/// Owner: grant signatures for the people a note is shared with whose
/// current key carries none yet (shared before grants were signed), or one
/// by someone `log` no longer has as an owner (their apps take a key only
/// from an owner), or — with `hybrid`, the server taking hybrid signatures
/// (#79) — one without its second half, which their apps require once an
/// owner proof gives the signer's post-quantum keys; as far as `log` has it
/// shared with them.
pub fn missing_grant_signatures(
    owner: &AccountSecret,
    log: &MemberLog,
    vault_id: &str,
    object_id: &str,
    ring: &VaultKeyring,
    shares: &[ObjectShareInfo],
    hybrid: bool,
) -> Vec<GrantSignature> {
    let Some((epoch, key)) = ring.current() else {
        return vec![];
    };
    shares
        .iter()
        .filter(|s| {
            let by_former_owner = match (&log.state, &s.signed_by) {
                (Some(st), Some(by)) => !st.is_owner(by),
                _ => false,
            };
            let lacks_pq = hybrid && !s.key_pq_signed;
            s.has_current_key && (!s.key_signed || by_former_owner || lacks_pq)
        })
        .filter(|s| log.vouches_for_share(object_id, s))
        .map(|s| {
            let (signature, pq_signature) =
                grant(owner, vault_id, object_id, &s.user.id, epoch, key, hybrid);
            GrantSignature {
                user_id: s.user.id.clone(),
                epoch,
                signature,
                pq_signature,
            }
        })
        .collect()
}

/// The most grant signatures one `PUT …/keys/signatures` carries: with both
/// halves (~6.3 KB of JSON each), well inside its 1 MiB.
pub const GRANTS_PER_REQUEST: usize = 100;

/// The entry for sharing a note with someone (their key pinned).
pub fn share(object_id: &str, user_id: &str, role: Role, key: &AccountPublic) -> LogBody {
    LogBody::Share {
        object_id: object_id.to_string(),
        member: LogMember::new(user_id, role, key),
    }
}

/// The entry for moving to the newest epoch of `ring` (after `rotate`).
pub fn rotation(vault_id: &str, ring: &VaultKeyring) -> Option<LogBody> {
    let (epoch, key) = ring.current()?;
    Some(LogBody::Rotate {
        epoch,
        key_commit: key_commitment(vault_id, epoch, key),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notekpr_core::keys::VaultKey;
    use notekpr_core::protocol::{PrincipalKind, PublicAccountKey, PublicUser};

    struct P {
        id: String,
        secret: AccountSecret,
    }

    fn p(id: &str) -> P {
        P {
            id: id.into(),
            secret: AccountSecret::generate(),
        }
    }

    fn info(p: &P, role: Role, with_key: bool) -> MemberInfo {
        let public = p.secret.public();
        MemberInfo {
            user: PublicUser {
                id: p.id.clone(),
                display_name: p.id.clone(),
                email: None,
                kind: PrincipalKind::Human,
                account_key: with_key.then(|| {
                    PublicAccountKey::new(&p.id, 1, &public, &p.secret.sign_account_key(&p.id, 1))
                }),
            },
            role,
            has_current_key: false,
            added_at: 0,
            added_by: None,
        }
    }

    fn vault(owner: &P) -> (MemberLog, VaultKeyring) {
        let mut ring = VaultKeyring::new("v");
        ring.insert(1, VaultKey::generate());
        let body = LogBody::Create {
            owner: LogMember::new(&owner.id, Role::Owner, &owner.secret.public()),
            key_commit: key_commitment("v", 1, ring.get(1).unwrap()),
        };
        let first = MemberLog::default()
            .next(&owner.secret, &owner.id, "v", body, 1)
            .unwrap();
        let log = MemberLog::verify("v", &owner.secret.public(), vec![first], None).unwrap();
        (log, ring)
    }

    fn push(log: &mut MemberLog, by: &P, body: LogBody, anchor: &AccountPublic) {
        let e = log.next(&by.secret, &by.id, "v", body, 2).unwrap();
        let mut entries = log.entries.clone();
        entries.push(e);
        *log = MemberLog::verify(
            "v",
            anchor,
            entries,
            log.head().as_ref().map(|(s, h)| (*s, h.as_slice())),
        )
        .unwrap();
    }

    #[test]
    fn only_members_the_owner_vouched_for_are_trusted() {
        let (alice, bob, eve) = (p("alice"), p("bob"), p("eve"));
        let anchor = alice.secret.public();
        let (mut log, _) = vault(&alice);
        push(
            &mut log,
            &alice,
            LogBody::Add {
                member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
            },
            &anchor,
        );
        assert!(log.vouches_for(&info(&bob, Role::Editor, true)));
        assert!(
            !log.vouches_for(&info(&bob, Role::Viewer, true)),
            "other role"
        );
        assert!(
            !log.vouches_for(&info(&eve, Role::Editor, true)),
            "never added"
        );
        // The server swaps bob's key.
        let mut fake = info(&bob, Role::Editor, true);
        fake.user.account_key = info(&eve, Role::Editor, true)
            .user
            .account_key
            .map(|mut k| {
                k.user_id = "bob".into();
                k
            });
        assert!(!log.vouches_for(&fake));
        // A changed key (Bob reset his account) is told apart from someone
        // never added; an invalid one is neither.
        assert!(!log.key_changed(&fake));
        let reset = info(&p("bob"), Role::Editor, true);
        assert!(!log.vouches_for(&reset) && log.key_changed(&reset));
        assert!(!log.key_changed(&info(&bob, Role::Editor, true)));
        assert!(!log.key_changed(&info(&eve, Role::Editor, true)));
        let all = [
            info(&alice, Role::Owner, true),
            info(&bob, Role::Editor, true),
            info(&eve, Role::Editor, true),
        ];
        let bad: Vec<&str> = log
            .unvouched(&all)
            .iter()
            .map(|m| m.user.id.as_str())
            .collect();
        assert_eq!(bad, vec!["eve"]);
        // Without a log (older vaults) the list is taken as is.
        assert!(MemberLog::default().vouches_for(&info(&eve, Role::Editor, true)));
    }

    #[test]
    fn pending_members_get_pinned_before_they_get_keys() {
        let (alice, bob) = (p("alice"), p("bob"));
        let anchor = alice.secret.public();
        let (mut log, _) = vault(&alice);
        push(
            &mut log,
            &alice,
            LogBody::Add {
                member: log_member("bob", Role::Viewer, None),
            },
            &anchor,
        );
        assert!(log.vouches_for(&info(&bob, Role::Viewer, false)));
        let now_with_keys = [info(&bob, Role::Viewer, true)];
        assert!(!log.vouches_for(&now_with_keys[0]));
        assert_eq!(log.to_pin(&now_with_keys).len(), 1);
        push(
            &mut log,
            &alice,
            LogBody::Rekey {
                member: log_member("bob", Role::Viewer, Some(&bob.secret.public())),
            },
            &anchor,
        );
        assert!(log.vouches_for(&now_with_keys[0]));
        assert!(log.to_pin(&now_with_keys).is_empty());
    }

    #[test]
    fn keys_the_owner_never_committed_to_are_refused() {
        let alice = p("alice");
        let anchor = alice.secret.public();
        let (mut log, mut ring) = vault(&alice);
        assert_eq!(log.check_keyring(&ring), Ok(()));
        ring.insert(2, VaultKey::generate());
        assert_eq!(log.check_keyring(&ring), Err(KeyCheckError::Unannounced(2)));
        push(&mut log, &alice, rotation("v", &ring).unwrap(), &anchor);
        assert_eq!(log.check_keyring(&ring), Ok(()));
        let mut injected = VaultKeyring::new("v");
        injected.insert(1, ring.get(1).unwrap().clone());
        injected.insert(2, VaultKey::generate());
        assert_eq!(
            log.check_keyring(&injected),
            Err(KeyCheckError::Mismatch(2))
        );
    }

    #[test]
    fn a_rolled_back_or_rewritten_log_is_noticed() {
        let (alice, bob) = (p("alice"), p("bob"));
        let anchor = alice.secret.public();
        let (mut log, _) = vault(&alice);
        push(
            &mut log,
            &alice,
            LogBody::Add {
                member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
            },
            &anchor,
        );
        let (seq, hash) = log.head().unwrap();
        // Served only the first entry again (rolled back), or nothing.
        let older = log.entries[..1].to_vec();
        assert!(MemberLog::verify("v", &anchor, older, Some((seq, &hash))).is_err());
        assert!(MemberLog::verify("v", &anchor, vec![], Some((seq, &hash))).is_err());
        assert!(MemberLog::verify("v", &anchor, log.entries.clone(), Some((seq, &hash))).is_ok());
    }

    /// A note's keys go only to whom the log has it shared with, in that role
    /// and with that key: never to someone the server lists on its own.
    #[test]
    fn only_logged_recipients_get_a_notes_keys() {
        let (alice, bob, eve) = (p("alice"), p("bob"), p("eve"));
        let anchor = alice.secret.public();
        let share_of = |who: &P, role: Role| ObjectShareInfo {
            user: info(who, role.clone(), true).user,
            role,
            added_at: 0,
            added_by: None,
            has_current_key: false,
            key_signed: false,
            signed_by: None,
            key_pq_signed: false,
        };
        // Before the log, the server's word (vaults from before it).
        assert!(MemberLog::default().vouches_for_share("n", &share_of(&eve, Role::Viewer)));

        let (mut log, _) = vault(&alice);
        push(
            &mut log,
            &alice,
            share("n", "bob", Role::Viewer, &bob.secret.public()),
            &anchor,
        );
        assert!(log.vouches_for_share("n", &share_of(&bob, Role::Viewer)));
        // Not as an editor, not another note, not Eve.
        assert!(!log.vouches_for_share("n", &share_of(&bob, Role::Editor)));
        assert!(!log.vouches_for_share("m", &share_of(&bob, Role::Viewer)));
        assert!(!log.vouches_for_share("n", &share_of(&eve, Role::Viewer)));
        // Nor Bob with a key the log never pinned for him.
        let swapped = P {
            id: "bob".into(),
            secret: AccountSecret::generate(),
        };
        assert!(!log.vouches_for_share("n", &share_of(&swapped, Role::Viewer)));
        // Given again: in the role the log has, whatever the server says.
        assert_eq!(
            log.share_role("n", "bob", &Role::Editor),
            Some(Role::Viewer)
        );
        assert_eq!(log.share_role("n", "eve", &Role::Viewer), None);
    }

    /// The people a note is shared with take its key only from an owner:
    /// one signed by someone who no longer is gets signed again, as does one
    /// never signed; one an owner signed doesn't.
    #[test]
    fn a_key_signed_by_a_former_owner_is_signed_again() {
        let (alice, bob, carol) = (p("alice"), p("bob"), p("carol"));
        let anchor = alice.secret.public();
        let (mut log, _) = vault(&alice);
        for body in [
            LogBody::Add {
                member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
            },
            LogBody::MakeOwner {
                user_id: "bob".into(),
            },
            share("n", "carol", Role::Viewer, &carol.secret.public()),
        ] {
            push(&mut log, &alice, body, &anchor);
        }
        let mut ring = VaultKeyring::new("v");
        ring.insert(0x8000_0001, VaultKey::generate());
        let carols = |signed_by: Option<&str>| ObjectShareInfo {
            user: info(&carol, Role::Viewer, true).user,
            role: Role::Viewer,
            added_at: 0,
            added_by: None,
            has_current_key: true,
            key_signed: signed_by.is_some(),
            signed_by: signed_by.map(str::to_string),
            key_pq_signed: false,
        };
        let missing = |log: &MemberLog, signed_by| {
            missing_grant_signatures(
                &alice.secret,
                log,
                "v",
                "n",
                &ring,
                &[carols(signed_by)],
                false,
            )
        };
        assert!(missing(&log, Some("bob")).is_empty());
        assert!(missing(&log, Some("alice")).is_empty());
        assert_eq!(missing(&log, None).len(), 1);

        push(
            &mut log,
            &alice,
            LogBody::Role {
                user_id: "bob".into(),
                role: Role::Editor,
            },
            &anchor,
        );
        let again = missing(&log, Some("bob"));
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].user_id, "carol");
        assert!(missing(&log, Some("alice")).is_empty());

        // With the server taking hybrid signatures (#79): a grant without
        // its second half is signed again, with both, which check out with
        // the owner's ML-DSA key; one with both isn't.
        let lacking = carols(Some("alice"));
        let signed =
            missing_grant_signatures(&alice.secret, &log, "v", "n", &ring, &[lacking], true);
        assert_eq!(signed.len(), 1);
        let (epoch, key) = ring.current().unwrap();
        let ml_dsa = alice.secret.pq_public().ml_dsa_public;
        assert!(memberlog::verify_note_grant(
            &anchor,
            Some(&ml_dsa),
            "v",
            "n",
            "carol",
            epoch,
            key,
            &signed[0].signature,
            signed[0].pq_signature.as_deref(),
        ));
        let both = ObjectShareInfo {
            key_pq_signed: true,
            ..carols(Some("alice"))
        };
        assert!(
            missing_grant_signatures(&alice.secret, &log, "v", "n", &ring, &[both], true)
                .is_empty()
        );
        // And `sign_grants` signs both halves then too.
        let mut env = [KeyEnvelope {
            user_id: "carol".into(),
            epoch,
            envelope: vec![],
            signature: None,
            pq_signature: None,
            signed_by: None,
        }];
        sign_grants(&alice.secret, "v", "n", &ring, &mut env, true);
        assert!(env[0].pq_signature.is_some());
        sign_grants(&alice.secret, "v", "n", &ring, &mut env, false);
        assert!(env[0].signature.is_some() && env[0].pq_signature.is_none());
    }

    /// A synced copy of the settings, even one saved as the newest, never
    /// makes a device forget or change whom it trusts, nor take a log head
    /// back.
    #[test]
    fn a_synced_copy_never_drops_what_this_device_trusts() {
        let map = |kv: &[(&str, &str)]| -> BTreeMap<String, String> {
            kv.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let mine = map(&[("bob", "fp-bob"), ("carol", "fp-carol")]);
        let mut theirs = map(&[("carol", "fp-other"), ("dave", "fp-dave")]);
        assert!(keep_known(&mut theirs, &mine));
        assert_eq!(
            theirs,
            map(&[
                ("bob", "fp-bob"),
                ("carol", "fp-carol"),
                ("dave", "fp-dave")
            ])
        );
        // Only a different one: ours is kept, but nothing lacked (nothing
        // to save again).
        let mut theirs = map(&[("bob", "fp-bob"), ("carol", "fp-other")]);
        assert!(!keep_known(&mut theirs, &mine));
        assert_eq!(theirs, mine);

        let head = |seq, h: u8| LogHead {
            seq,
            hash: vec![h; 32],
        };
        let mine: LogHeads = [("v".to_string(), head(4, 1)), ("w".to_string(), head(2, 1))].into();
        let mut theirs: LogHeads = [
            ("v".to_string(), head(3, 9)),
            ("w".to_string(), head(2, 9)),
            ("x".to_string(), head(1, 1)),
        ]
        .into();
        assert!(keep_heads(&mut theirs, &mine));
        assert_eq!(theirs["v"], head(4, 1), "never taken back");
        assert_eq!(theirs["w"], head(2, 1), "at the same position, ours");
        assert_eq!(theirs["x"], head(1, 1));
        let mut further: LogHeads = [("v".to_string(), head(5, 2))].into();
        keep_heads(&mut further, &mine);
        assert_eq!(further["v"], head(5, 2), "a further one stays");
        assert_eq!(further["w"], head(2, 1));
    }

    /// A device that never saw the vault knows where its log stood from the
    /// synced heads: shown an older log, or none at all (a vault "from
    /// before the log"), it refuses it.
    #[test]
    fn a_synced_head_holds_on_a_new_device() {
        let (alice, bob) = (p("alice"), p("bob"));
        let anchor = alice.secret.public();
        let (mut log, _) = vault(&alice);
        let mut heads = LogHeads::new();
        assert!(note_head(&mut heads, "v", log.head()));
        push(
            &mut log,
            &alice,
            LogBody::Add {
                member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
            },
            &anchor,
        );
        assert!(note_head(&mut heads, "v", log.head()));
        // An older head never replaces a further one.
        let first = log.entries[0].hash().to_vec();
        assert!(!note_head(&mut heads, "v", Some((0, first.clone()))));
        let head = heads["v"].clone();
        assert_eq!(head.seq, 1);

        let fresh = |entries| MemberLog::verify("v", &anchor, entries, None).unwrap();
        assert_eq!(fresh(log.entries.clone()).check_head(&head), Ok(()));
        assert_eq!(
            fresh(log.entries[..1].to_vec()).check_head(&head),
            Err(LogError::Fork(1))
        );
        assert_eq!(fresh(vec![]).check_head(&head), Err(LogError::Fork(1)));
        // Another history with the same length doesn't pass either.
        let (other, _) = vault(&alice);
        let mut other = other;
        push(
            &mut other,
            &alice,
            LogBody::Add {
                member: log_member("eve", Role::Editor, Some(&p("eve").secret.public())),
            },
            &anchor,
        );
        assert_eq!(
            fresh(other.entries).check_head(&head),
            Err(LogError::Fork(1))
        );

        // Saved on two devices: the further head of each vault stays.
        let mut theirs = LogHeads::new();
        note_head(&mut theirs, "v", Some((0, first)));
        note_head(&mut theirs, "w", Some((3, vec![7; 32])));
        merge_heads(&mut theirs, &heads);
        assert_eq!(theirs["v"], head);
        assert_eq!(theirs["w"].seq, 3);
    }

    #[test]
    fn a_log_starts_once() {
        let alice = p("alice");
        let (log, ring) = vault(&alice);
        let cp = checkpoint(
            "v",
            &ring,
            &[("alice".into(), Role::Owner, Some(alice.secret.public()))],
        )
        .unwrap();
        assert!(
            log.next(&alice.secret, "alice", "v", cp.clone(), 3)
                .is_none()
        );
        assert!(
            MemberLog::default()
                .next(&alice.secret, "alice", "v", cp, 3)
                .is_some()
        );
        assert!(
            MemberLog::default()
                .next(
                    &alice.secret,
                    "alice",
                    "v",
                    LogBody::Remove {
                        user_id: "x".into()
                    },
                    3
                )
                .is_none()
        );
    }

    #[test]
    fn a_removal_and_the_new_key_are_signed_one_after_the_other() {
        let (alice, bob) = (p("alice"), p("bob"));
        let anchor = alice.secret.public();
        let (mut log, mut ring) = vault(&alice);
        push(
            &mut log,
            &alice,
            LogBody::Add {
                member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
            },
            &anchor,
        );
        ring.insert(2, VaultKey::generate());
        let remove = log.next(
            &alice.secret,
            "alice",
            "v",
            LogBody::Remove {
                user_id: "bob".into(),
            },
            3,
        );
        let rotate = log
            .next_after(
                &alice.secret,
                "alice",
                "v",
                remove.as_ref(),
                rotation("v", &ring).unwrap(),
                3,
            )
            .unwrap();
        let mut entries = log.entries.clone();
        entries.extend(remove);
        entries.push(rotate);
        let after = MemberLog::verify("v", &anchor, entries, None).unwrap();
        assert!(!after.vouches_for(&info(&bob, Role::Editor, true)));
        assert_eq!(after.check_keyring(&ring), Ok(()));
        // Without a log, neither is signed.
        let none = MemberLog::default();
        assert!(
            none.next_after(
                &alice.secret,
                "alice",
                "v",
                None,
                rotation("v", &ring).unwrap(),
                3
            )
            .is_none()
        );
    }
}

// ---------------------------------------------------------------- invitations

/// What an owner's app sends to add whoever accepted an invitation
/// (docs/protocol.md §5.6): `POST /vaults/{v}/members`, or for a note
/// `POST /vaults/{v}/objects/{o}/shares`.
#[derive(Clone, Debug)]
pub enum Completion {
    Member(notekpr_core::protocol::AddMemberRequest),
    Share {
        object_id: String,
        req: notekpr_core::protocol::AddObjectShareRequest,
        /// Once they're in, the note's comments so far go to everyone it
        /// is shared with (`VaultReplica::carry_comments`): the inviter
        /// said so.
        with_comments: bool,
    },
}

/// Why an accepted invitation isn't completed by this app now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotCompleted {
    /// The invitation (or who accepted it) doesn't pass
    /// [`notekpr_core::invitation::check_accepted`].
    Refused(notekpr_core::invitation::NotAdded),
    /// The vault has no verified log yet (its owners' apps start it).
    NoLog,
    /// The note's keys aren't here (not shared yet, or not loaded).
    NoNoteKey,
    /// Wrapping the key failed.
    Key(String),
    /// They have no post-quantum keys the app could check, and the server
    /// takes them (#79): nobody is added without.
    NoPqKeys,
}

impl std::fmt::Display for NotCompleted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotCompleted::Refused(why) => write!(f, "{why}"),
            NotCompleted::NoLog => f.write_str("the vault's membership log isn't verified yet"),
            NotCompleted::NoNoteKey => f.write_str("the note's key isn't loaded"),
            NotCompleted::Key(e) => write!(f, "{e}"),
            NotCompleted::NoPqKeys => {
                f.write_str("their post-quantum keys aren't there yet, or don't check out")
            }
        }
    }
}

/// The request that adds whoever accepted `inv`, signed by `signer` (an
/// owner) on `log` as verified just now, with the vault's keys (`vault`)
/// or, for a note, the note's (`note`). `pinned`: the fingerprint this app
/// pinned for whoever accepted, if any; `kem`: their KEM key, if they have
/// one (`pq::kem_keys`, checked with the key they accepted with), and their
/// post-quantum keys, which the entry lists with `hybrid` (the server takes
/// them, #79: nobody is added without). Also gives who accepted and the key
/// wrapped to, for the app to pin.
#[allow(clippy::too_many_arguments)]
pub fn completion(
    log: &MemberLog,
    account: &AccountSecret,
    signer: &str,
    vault: &VaultKeyring,
    note: Option<&VaultKeyring>,
    inv: &notekpr_core::protocol::SentInvitation,
    pinned: Option<&str>,
    kem: &notekpr_core::engine::KemKeys,
    hybrid: bool,
    now: i64,
) -> Result<
    (
        Completion,
        notekpr_core::protocol::PublicUser,
        AccountPublic,
    ),
    NotCompleted,
> {
    use notekpr_core::protocol::{AddMemberRequest, AddObjectShareRequest};
    let state = log.state.as_ref().ok_or(NotCompleted::NoLog)?;
    if !log.sendable(hybrid) {
        return Err(NotCompleted::NoPqKeys);
    }
    // Their acceptance, both halves, with the keys `kem` checked for them.
    let accepter_pq = inv.accepted.as_ref().and_then(|a| kem.pq(&a.user.id));
    let (user, key) =
        notekpr_core::invitation::check_accepted(state, inv, now, pinned, accepter_pq)
            .map_err(NotCompleted::Refused)?;
    let user = user.clone();
    let entry = |body| {
        log.next(account, signer, &inv.vault_id, body, now)
            .ok_or(NotCompleted::NoLog)
    };
    let member = log.listing(&user.id, inv.role.clone(), Some(&key), kem, hybrid);
    // Sealed to the very keys the entry lists: where the log has theirs,
    // `kem` must have checked those (`pq::check_with_log`), never others or
    // none.
    if (hybrid && member.pq.is_none())
        || (member.pq.is_some() && kem.pq(&user.id) != member.pq.as_ref())
    {
        return Err(NotCompleted::NoPqKeys);
    }
    let done = match &inv.object_id {
        None => {
            let env = notekpr_core::engine::share_envelope(vault, &user, kem)
                .map_err(|e| NotCompleted::Key(e.to_string()))?;
            Completion::Member(AddMemberRequest {
                user_id: user.id.clone(),
                role: inv.role.clone(),
                key_envelope: Some(env),
                log_entry: Some(entry(LogBody::Add { member })?),
                invitation_id: Some(inv.id.clone()),
            })
        }
        Some(o) => {
            let ring = note.ok_or(NotCompleted::NoNoteKey)?;
            let mut env = [
                notekpr_core::engine::object_share_envelope(ring, o, &user, kem)
                    .map_err(|e| NotCompleted::Key(e.to_string()))?,
            ];
            sign_grants(account, &inv.vault_id, o, ring, &mut env, hybrid);
            let [env] = env;
            Completion::Share {
                object_id: o.clone(),
                req: AddObjectShareRequest {
                    user_id: user.id.clone(),
                    role: inv.role.clone(),
                    envelope: env,
                    log_entry: Some(entry(LogBody::Share {
                        object_id: o.clone(),
                        member,
                    })?),
                    invitation_id: Some(inv.id.clone()),
                },
                with_comments: inv.with_comments,
            }
        }
    };
    Ok((done, user, key))
}

/// A new invitation to vault `vault_id` (or its note `object_id`, with its
/// comments so far if `with_comments`) for `to`, signed by `inviter` (`me`)
/// at `now` — with both halves when `hybrid` (#79) — the request, its id
/// chosen here. An address is kept as
/// [`notekpr_core::invitation::normalize_email`] makes it; `None` if `to`
/// names nobody valid.
#[allow(clippy::too_many_arguments)]
pub fn invitation(
    inviter: &AccountSecret,
    me: &str,
    vault_id: &str,
    object_id: Option<&str>,
    to: notekpr_core::invitation::Invitee,
    role: Role,
    with_comments: bool,
    now: i64,
    hybrid: bool,
) -> Option<notekpr_core::protocol::CreateInvitationRequest> {
    let with_comments = with_comments && object_id.is_some();
    use notekpr_core::invitation::{self, Invitee, Terms};
    let id = notekpr_core::random_id();
    let (user_id, email) = match to {
        Invitee::User(u) => (Some(u.to_string()), None),
        Invitee::Email(a) => (None, Some(invitation::normalize_email(a)?)),
    };
    let invitee = match (&user_id, &email) {
        (Some(u), _) => Invitee::User(u),
        (_, Some(e)) => Invitee::Email(e),
        _ => return None,
    };
    let terms = Terms {
        id: &id,
        vault_id,
        object_id,
        invited_by: me,
        invitee,
        role: &role,
        created_at: now,
        with_comments,
    };
    let (signature, pq_signature) = if hybrid {
        let s = invitation::sign_hybrid(inviter, &terms);
        (s.signature, Some(s.pq_signature))
    } else {
        (invitation::sign(inviter, &terms), None)
    };
    Some(notekpr_core::protocol::CreateInvitationRequest {
        id,
        object_id: object_id.map(Into::into),
        user_id,
        email,
        role,
        created_at: now,
        signature,
        with_comments,
        pq_signature,
    })
}

/// The signature accepting `inv` as `me` — and its second half when
/// `hybrid` (#79) —, if it is really from whom it says (its inviter's
/// self-signed key, and the one `pinned` for them, if any; with their
/// post-quantum keys as the app pinned them, `inviter_pq`, a second half
/// the invitation carries must verify): `None` otherwise, and the app
/// doesn't offer to accept it.
pub fn acceptance(
    account: &AccountSecret,
    me: &str,
    inv: &notekpr_core::protocol::ReceivedInvitation,
    pinned: Option<&str>,
    inviter_pq: Option<&AccountPq>,
    hybrid: bool,
) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let key = inv.verified_inviter(inviter_pq)?;
    if pinned.is_some_and(|p| p != key.fingerprint()) {
        return None;
    }
    let terms = inv.terms()?;
    Some(if hybrid {
        let s = notekpr_core::invitation::sign_acceptance_hybrid(account, &terms, me);
        (s.signature, Some(s.pq_signature))
    } else {
        (
            notekpr_core::invitation::sign_acceptance(account, &terms, me),
            None,
        )
    })
}

/// The last moment an invitation or acceptance from before #79 gets its
/// second half from its maker's app: 2027-03-01 UTC (ms). Whatever the
/// person's settings say, the backfill ends with it — a server can hide the
/// settings that say when their apps first saw hybrid signatures, and then
/// "first" would be now. Invitations are completed at most
/// [`invitation::MAX_AGE_MS`](notekpr_core::invitation::MAX_AGE_MS) after
/// they were made: from 2027-05-30, nothing it signed is any use.
pub const BACKFILL_UNTIL: i64 = 1_803_859_200_000;

/// Whether one's own invitation or acceptance made at `created_at` and
/// lacking a second half is taken as one's own from before #79, to add it:
/// made before one of the person's apps first saw the server take hybrid
/// signatures (`hybrid_seen_at`, 0: none has) and before
/// [`BACKFILL_UNTIL`], and still fresh enough to be completed at `now`
/// ([`invitation::in_time`](notekpr_core::invitation::in_time)), so none is
/// from 2027-05-30. What's listed is the server's word, and one's own since
/// have both halves already: one without from since isn't one's own, and
/// signing it would complete someone else's forgery.
pub fn backfills(hybrid_seen_at: i64, now: i64, created_at: i64) -> bool {
    hybrid_seen_at > 0
        && created_at < hybrid_seen_at.min(BACKFILL_UNTIL)
        && notekpr_core::invitation::in_time(created_at, now)
}

/// The second half of one's own invitation (`inv` sent by `me`) or
/// acceptance, made before #79, for `PUT /invitations/{id}/pq-signature`.
pub fn invitation_pq_signature(
    account: &AccountSecret,
    inv: &notekpr_core::protocol::SentInvitation,
) -> Option<Vec<u8>> {
    Some(notekpr_core::invitation::sign_hybrid(account, &inv.terms()?).pq_signature)
}

/// [`invitation_pq_signature`] for one's acceptance of `inv` as `me`.
pub fn acceptance_pq_signature(
    account: &AccountSecret,
    me: &str,
    inv: &notekpr_core::protocol::ReceivedInvitation,
) -> Option<Vec<u8>> {
    Some(notekpr_core::invitation::sign_acceptance_hybrid(account, &inv.terms()?, me).pq_signature)
}
