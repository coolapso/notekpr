//! Post-quantum keys on the client side (#77, #78): checking the keys the
//! server shows for people against their pinned account keys, pinning them,
//! and deciding whom keys are sealed to.
//!
//! The rules every client applies:
//! * Someone's KEM key is used only if all its signatures verify with their
//!   pinned account key (and with their ML-DSA key, which their account key
//!   introduces): `AccountPqKeys::verify`.
//! * The first time, their keys' hash is pinned (`pq_pins`, beside `pins` in
//!   the synced settings, kept as `pins` are: `members::keep_known`). Later,
//!   other keys are refused like a changed account key.
//! * Someone pinned with keys whom the server shows without them is refused
//!   too, never sealed to with X25519 alone: that's what a server hiding
//!   their keys would want.
//! * Once one's server listed the KEM suite, it's remembered (per account,
//!   never unset): a server that stops listing it is refused, not believed.
//!   The same for hybrid signatures (#79).
//! * Where a vault's membership log has someone's keys (#79), keys are
//!   sealed to those, and the server must show the same: it can no longer
//!   hide them from an app that never saw them ([`check_with_log`]).
//! * An owner's app writes into a vault's log the keys of whoever it lists
//!   without, its own first ([`pq_keys_entries`]).
//!
//! What's left: someone first seen once Ed25519 can be forged; their keys
//! are whatever the server shows then (docs/security.md).

use std::collections::BTreeMap;

use notekpr_core::engine::KemKeys;
use notekpr_core::keys::{AccountPq, AccountPublic, AccountSecret};
use notekpr_core::memberlog::{LogBody, LogState};
use notekpr_core::protocol::AccountPqKeys;

/// Why nothing may be sealed to someone ([`check`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Other keys than those pinned for them.
    Changed,
    /// Pinned with keys, now shown without.
    Missing,
    /// Keys whose signatures don't verify with their account key (or for
    /// someone else).
    Invalid,
}

/// What came of someone's post-quantum keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PqStatus {
    /// First seen: checked and now pinned.
    New(AccountPq),
    /// As pinned.
    Match(AccountPq),
    /// They have none yet (and never had, as far as we know): sealed to
    /// with X25519 as before.
    None,
    Refused(Refusal),
}

/// Check what the server shows as `user_id`'s post-quantum keys (`shown`;
/// `None`: none, or the server didn't answer with any) against their
/// account key (`account`, already checked against its own pin), and the
/// pin. A new pin goes into `pins`; nothing else changes there.
pub fn check(
    pins: &mut BTreeMap<String, String>,
    user_id: &str,
    account: &AccountPublic,
    shown: Option<&AccountPqKeys>,
) -> PqStatus {
    let Some(keys) = shown else {
        return if pins.contains_key(user_id) {
            PqStatus::Refused(Refusal::Missing)
        } else {
            PqStatus::None
        };
    };
    if keys.user_id != user_id {
        return PqStatus::Refused(Refusal::Invalid);
    }
    let Ok(pq) = keys.verify(account) else {
        return PqStatus::Refused(Refusal::Invalid);
    };
    pin(pins, user_id, pq)
}

fn pin(pins: &mut BTreeMap<String, String>, user_id: &str, pq: AccountPq) -> PqStatus {
    let pin = pq.pin();
    match pins.get(user_id) {
        None => {
            pins.insert(user_id.to_string(), pin);
            PqStatus::New(pq)
        }
        Some(p) if *p == pin => PqStatus::Match(pq),
        Some(_) => PqStatus::Refused(Refusal::Changed),
    }
}

/// [`check`], for someone whose post-quantum keys a vault's membership log
/// has (`logged`, `LogState::pq_of`): those are what keys are sealed to,
/// and the server must show the same, checked as [`check`] does; others,
/// or none, are refused. Without `logged`, [`check`].
pub fn check_with_log(
    pins: &mut BTreeMap<String, String>,
    user_id: &str,
    account: &AccountPublic,
    shown: Option<&AccountPqKeys>,
    logged: Option<&AccountPq>,
) -> PqStatus {
    let Some(logged) = logged else {
        return check(pins, user_id, account, shown);
    };
    let Some(keys) = shown else {
        return PqStatus::Refused(Refusal::Missing);
    };
    if keys.user_id != user_id {
        return PqStatus::Refused(Refusal::Invalid);
    }
    match keys.verify(account) {
        Err(_) => PqStatus::Refused(Refusal::Invalid),
        Ok(pq) if pq != *logged => PqStatus::Refused(Refusal::Changed),
        Ok(pq) => pin(pins, user_id, pq),
    }
}

/// Someone keys may be sealed to, for [`kem_keys`]: their user id, their
/// account key (checked against its pin), the post-quantum keys the server
/// shows for them, and those the vault's membership log has, if any.
pub type Person<'a> = (
    &'a str,
    &'a AccountPublic,
    Option<&'a AccountPqKeys>,
    Option<&'a AccountPq>,
);

/// [`check_with_log`] for each of `people` into the KEM keys to seal to,
/// and whom nothing may be sealed to, with why. Everyone pinned whose keys
/// aren't among them is refused too: left out by mistake, they'd get a box
/// sealed with X25519 alone.
pub fn kem_keys<'a>(
    pins: &mut BTreeMap<String, String>,
    people: impl IntoIterator<Item = Person<'a>>,
) -> (KemKeys, Vec<(String, Refusal)>) {
    let mut kem = KemKeys::none();
    for pinned in pins.keys() {
        kem.refuse(pinned);
    }
    let mut refused = Vec::new();
    for (user_id, account, shown, logged) in people {
        match check_with_log(pins, user_id, account, shown, logged) {
            PqStatus::New(k) | PqStatus::Match(k) => kem.insert_pq(user_id, k),
            PqStatus::None => {}
            PqStatus::Refused(why) => {
                kem.refuse(user_id);
                refused.push((user_id.to_string(), why));
            }
        }
    }
    (kem, refused)
}

/// The server stopped listing the KEM suite after one of our apps saw it
/// listed ([`server_takes_kem`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KemWithdrawn;

impl std::fmt::Display for KemWithdrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the server no longer says it takes post-quantum keys, though it did: \
             it may be an older server, or one that wants keys sealed without them",
        )
    }
}

/// Whether to use post-quantum keys with this server: `listed`, what its
/// `GET /info` says (`kem_suites` has ours); `seen`, whether one of the
/// person's apps saw it listed before (kept per account, set here, never
/// unset). A server that stops listing it is refused.
pub fn server_takes_kem(seen: &mut bool, listed: bool) -> Result<bool, KemWithdrawn> {
    match (listed, *seen) {
        (true, _) => {
            *seen = true;
            Ok(true)
        }
        (false, true) => Err(KemWithdrawn),
        (false, false) => Ok(false),
    }
}

/// The server stopped listing hybrid signatures after one of our apps saw
/// them listed ([`server_takes_hybrid`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HybridWithdrawn;

impl std::fmt::Display for HybridWithdrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "the server no longer says it takes post-quantum signatures, though it did: \
             it may be an older server, which would break the vaults' membership logs",
        )
    }
}

/// Whether to sign with both halves and put post-quantum keys into
/// membership logs with this server (#79): `listed`, what its `GET /info`
/// says (`hybrid_signatures` has ours); `seen`, whether one of the person's
/// apps saw it listed before (kept per account, set here, never unset). A
/// server that stops listing them is refused: an older one would store
/// entries without their second half, and the log would never verify again.
pub fn server_takes_hybrid(seen: &mut bool, listed: bool) -> Result<bool, HybridWithdrawn> {
    match (listed, *seen) {
        (true, _) => {
            *seen = true;
            Ok(true)
        }
        (false, true) => Err(HybridWithdrawn),
        (false, false) => Ok(false),
    }
}

/// `bodies` ([`pq_keys_entries`]) split into those giving an owner of the
/// vault their keys, and the rest: an owner's keys go into the log only once
/// every grant of the vault's shared notes has both halves (people a note
/// is shared with need them from then on), the others' whenever.
pub fn owners_keys_apart(log: &LogState, bodies: Vec<LogBody>) -> (Vec<LogBody>, Vec<LogBody>) {
    bodies
        .into_iter()
        .partition(|b| b.subject().is_some_and(|u| log.is_owner(u)))
}

/// What an owner's app writes into a vault's membership log (#79): a
/// `PqKeys` entry for each person `log` lists without post-quantum keys
/// ([`LogState::lacking_pq`]), its own (`me`, with `account`'s keys) first,
/// then other owners, members and people notes are shared with — each with
/// the keys the server shows for them (`shown`), checked as [`check`] does
/// against the account key the log pins and `pins` (new ones pinned).
/// Those without keys yet are left for later; those whose keys don't check
/// out are refused, with why.
pub fn pq_keys_entries(
    log: &LogState,
    me: &str,
    account: &AccountSecret,
    shown: &BTreeMap<String, AccountPqKeys>,
    pins: &mut BTreeMap<String, String>,
) -> (Vec<LogBody>, Vec<(String, Refusal)>) {
    let mut lacking = log.lacking_pq();
    // Our own first: an owner's entries need both halves once it's there.
    lacking.sort_by_key(|m| m.user_id != me);
    let mut bodies = Vec::new();
    let mut refused = Vec::new();
    for m in lacking {
        let pq = if m.user_id == me {
            if m.public().ok().flatten() != Some(account.public()) {
                continue;
            }
            account.pq_public()
        } else {
            let Ok(Some(key)) = m.public() else { continue };
            let Some(keys) = shown.get(&m.user_id) else {
                continue;
            };
            let verified = (keys.user_id == m.user_id)
                .then(|| keys.verify(&key).ok())
                .flatten();
            let Some(pq) = verified else {
                refused.push((m.user_id.clone(), Refusal::Invalid));
                continue;
            };
            match pins.get(&m.user_id) {
                Some(p) if *p != pq.pin() => {
                    refused.push((m.user_id.clone(), Refusal::Changed));
                    continue;
                }
                Some(_) => {}
                None => {
                    pins.insert(m.user_id.clone(), pq.pin());
                }
            }
            pq
        };
        bodies.push(LogBody::PqKeys {
            member: m.with_pq(Some(pq)),
        });
    }
    (bodies, refused)
}
