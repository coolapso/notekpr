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
//! Apps fetch what the server shows and keep the pins where they keep
//! them; what they decide with it is here, once: whom keys are sealed to
//! ([`check_people`], its pins kept with [`KemCheck::keep_pins`]), the keys
//! a log or an owner proof gives ([`check_bindings`]), whose keys a second
//! half of a signature is checked with ([`pinned_keys`]), and a pin after
//! an account reset ([`repin`]).
//!
//! What's left: someone first seen once Ed25519 can be forged; their keys
//! are whatever the server shows then (docs/security.md).

use std::collections::BTreeMap;

use notekpr_core::engine::KemKeys;
use notekpr_core::keys::{AccountPq, AccountPublic, AccountSecret};
use notekpr_core::memberlog::{LogBody, LogState, PqBinding, check_pq_pins};
use notekpr_core::protocol::{AccountPqKeys, PublicUser};

use crate::members::MemberLog;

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

impl Refusal {
    /// What became of their keys, as apps warn of it: "their post-quantum
    /// keys {} since they were pinned".
    pub fn phrase(self) -> &'static str {
        match self {
            Refusal::Changed => "changed",
            Refusal::Missing => "are missing",
            Refusal::Invalid => "don't check out",
        }
    }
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

/// What checking people's post-quantum keys gave ([`check_people`]).
#[derive(Clone, Debug, Default)]
pub struct KemCheck {
    /// The KEM keys to seal keys to.
    pub kem: KemKeys,
    /// Whom nothing may be sealed to, and why: left out, as for a changed
    /// account key.
    pub refused: Vec<(String, Refusal)>,
    /// Pins the check made, not kept yet ([`KemCheck::keep_pins`]).
    pub new_pins: BTreeMap<String, String>,
}

impl KemCheck {
    /// Whether the check refused `user_id` (in [`KemCheck::refused`]; `kem`
    /// also refuses everyone pinned whom the check left out).
    pub fn refuses(&self, user_id: &str) -> bool {
        self.refused.iter().any(|(id, _)| id == user_id)
    }

    /// Keep the pins the check made in `pins` ([`keep_pins`]).
    pub fn keep_pins(&self, pins: &mut BTreeMap<String, String>) {
        keep_pins(pins, &self.new_pins);
    }
}

/// [`kem_keys`] as apps check people: `people` (user id, account key
/// checked against its pin; ourselves left out) against `pins` (left as
/// they are), with the keys the server shows for them (`shown`, by user id)
/// and, where it has theirs, the vault's membership log (`log`); our own
/// keys added (`me`: our user id and account, if this app has it). The
/// pins made are in [`KemCheck::new_pins`], kept once what they're for
/// checked out.
pub fn check_people<'a>(
    pins: &BTreeMap<String, String>,
    me: Option<(&str, &AccountSecret)>,
    people: impl IntoIterator<Item = (&'a str, &'a AccountPublic)>,
    shown: &BTreeMap<String, AccountPqKeys>,
    log: Option<&MemberLog>,
) -> KemCheck {
    let mut after = pins.clone();
    let (mut kem, refused) = kem_keys(
        &mut after,
        people.into_iter().map(|(user_id, account)| {
            let logged = log.and_then(|l| l.pq_of(user_id, account));
            (user_id, account, shown.get(user_id), logged)
        }),
    );
    if let Some((user_id, account)) = me {
        kem.insert_own(user_id, account);
    }
    KemCheck {
        kem,
        refused,
        new_pins: made_since(pins, after),
    }
}

/// Pins a check made (`new`) into `pins`, never replacing one there (made
/// meanwhile, here or by another of the person's apps).
pub fn keep_pins(pins: &mut BTreeMap<String, String>, new: &BTreeMap<String, String>) {
    for (k, v) in new {
        pins.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

/// The pins in `after` that `before` didn't have.
fn made_since(
    before: &BTreeMap<String, String>,
    after: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    after
        .into_iter()
        .filter(|(k, _)| !before.contains_key(k))
        .collect()
}

/// The post-quantum key pairs a log or an owner proof gives people (#79),
/// checked against our own keys (`me`: user id and account), the account
/// keys pinned (`pins`) and the post-quantum keys pinned (`pq_pins`, left
/// as they are): `memberlog::check_pq_pins`. `Ok`: the pins it made, to
/// keep ([`keep_pins`]); `Err`: who has other keys than pinned.
pub fn check_bindings<'a>(
    bindings: impl IntoIterator<Item = PqBinding<'a>>,
    me: (&str, &AccountSecret),
    pins: &BTreeMap<String, String>,
    pq_pins: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let (user_id, account) = me;
    let (public, pq) = (account.public(), account.pq_public());
    let mut after = pq_pins.clone();
    check_pq_pins(bindings, (user_id, &public, &pq), pins, &mut after)?;
    Ok(made_since(pq_pins, after))
}

/// Someone's account key as the server shows them (`user`): for them and
/// self-signed, not checked against a pin. `None`: none, or not that.
pub fn shown_account_key(user: &PublicUser) -> Option<AccountPublic> {
    user.account_key
        .as_ref()
        .filter(|k| k.user_id == user.id)?
        .verify()
        .ok()
}

/// Someone's post-quantum keys as the server shows them (`shown`), if they
/// verify with their account key as shown (`account`:
/// [`shown_account_key`]) and are the ones pinned for them (`pin`): what a
/// second half of their signature is checked with (#79).
pub fn pinned_keys(pin: &str, account: &AccountPublic, shown: &AccountPqKeys) -> Option<AccountPq> {
    let pq = shown.verify(account).ok()?;
    (pq.pin() == pin).then_some(pq)
}

/// After someone's changed account key was accepted (they reset their
/// account): the pin of their new post-quantum keys as the server shows
/// them (`shown`), if they're `user_id`'s and their new account key
/// (`account`: [`shown_account_key`]) vouches for them. It replaces the pin
/// made with their old account, which would refuse them otherwise. `None`:
/// leave the pin as it is.
pub fn repin(
    user_id: &str,
    account: &AccountPublic,
    shown: Option<&AccountPqKeys>,
) -> Option<String> {
    let pq = shown
        .filter(|k| k.user_id == user_id)?
        .verify(account)
        .ok()?;
    Some(pq.pin())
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
