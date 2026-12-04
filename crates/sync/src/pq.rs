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
//!
//! What's left: someone first seen once Ed25519 can be forged; their keys
//! are whatever the server shows then (docs/security.md).

use std::collections::BTreeMap;

use notekpr_core::engine::KemKeys;
use notekpr_core::keys::AccountPublic;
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
    New(Vec<u8>),
    /// As pinned.
    Match(Vec<u8>),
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
    let pin = pq.pin();
    match pins.get(user_id) {
        None => {
            pins.insert(user_id.to_string(), pin);
            PqStatus::New(pq.kem_public)
        }
        Some(p) if *p == pin => PqStatus::Match(pq.kem_public),
        Some(_) => PqStatus::Refused(Refusal::Changed),
    }
}

/// [`check`] for each of `people` — `(user id, their pinned account key,
/// the keys the server shows)` — into the KEM keys to seal to, and whom
/// nothing may be sealed to, with why. Everyone pinned whose keys aren't
/// among them is refused too: left out by mistake, they'd get a box sealed
/// with X25519 alone.
pub fn kem_keys<'a>(
    pins: &mut BTreeMap<String, String>,
    people: impl IntoIterator<Item = (&'a str, &'a AccountPublic, Option<&'a AccountPqKeys>)>,
) -> (KemKeys, Vec<(String, Refusal)>) {
    let mut kem = KemKeys::none();
    for pinned in pins.keys() {
        kem.refuse(pinned);
    }
    let mut refused = Vec::new();
    for (user_id, account, shown) in people {
        match check(pins, user_id, account, shown) {
            PqStatus::New(k) | PqStatus::Match(k) => kem.insert(user_id, k),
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
