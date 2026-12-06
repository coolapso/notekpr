//! Whatever happens between edits, pushes, acknowledgements, lost
//! connections and merges, everything typed ends up on the server exactly
//! once per update id, and the server's copy equals the local text.

use std::collections::{BTreeMap, BTreeSet};

use notekpr_core::crypto::Purpose;
use notekpr_core::doc::NoteDoc;
use notekpr_core::engine::{VaultMeta, VaultReplica};
use notekpr_core::keys::{VaultKey, VaultKeyring};
use notekpr_core::protocol::{PushResult, Role};
use notekpr_sync::{Limits, Outbox};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum Op {
    Edit(usize, String),
    Plan,
    /// Acknowledge the first n updates of the last plan.
    Ack(usize),
    /// The connection dropped.
    Reset,
    /// The last plan could not be sent at all (socket closed).
    NotSent,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0..3usize, "[a-z ]{1,8}").prop_map(|(n, t)| Op::Edit(n, t)),
        2 => Just(Op::Plan),
        2 => (0..6usize).prop_map(Op::Ack),
        1 => Just(Op::Reset),
        1 => Just(Op::NotSent),
    ]
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(256)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    #[test]
    fn nothing_typed_is_lost(ops in prop::collection::vec(op(), 1..60)) {
        let mut ring = VaultKeyring::new("v");
        ring.insert(1, VaultKey::generate());
        let mut r = VaultReplica::new("v", Role::Editor, ring, VaultMeta::named("t"));
        let mut o = Outbox::default();
        let limits = Limits::default();
        // The server: stored updates by id, in log order.
        let mut stored: BTreeMap<String, (String, Vec<u8>)> = BTreeMap::new();
        let mut log: Vec<String> = Vec::new();
        let mut last: Vec<(String, String, Vec<u8>)> = Vec::new();
        let mut seq = 0;
        let store = |id: &str, obj: &str, ct: &[u8], seq: &mut i64,
                         stored: &mut BTreeMap<String, (String, Vec<u8>)>, log: &mut Vec<String>| {
            if !stored.contains_key(id) {
                stored.insert(id.to_string(), (obj.to_string(), ct.to_vec()));
                log.push(id.to_string());
            }
            *seq += 1;
            PushResult { client_update_id: id.to_string(), seq: *seq }
        };
        for op in ops {
            match op {
                Op::Edit(n, t) => {
                    let id = format!("n{n}");
                    let d = r.notes.entry(id.clone()).or_default();
                    let cur = d.text();
                    if let Some(u) = d.set_text(&format!("{cur}{t}")) {
                        r.local_change(&id, u).unwrap();
                    }
                }
                Op::Plan => {
                    last = o
                        .plan(&mut r, &limits)
                        .pushes
                        .into_iter()
                        .flatten()
                        .map(|u| (u.client_update_id, u.object_id, u.payload))
                        .collect();
                }
                Op::Ack(k) => {
                    let acked: Vec<PushResult> = last
                        .iter()
                        .take(k)
                        .map(|(id, obj, ct)| store(id, obj, ct, &mut seq, &mut stored, &mut log))
                        .collect();
                    o.on_ack(&mut r, &acked, true);
                    last.drain(..k.min(last.len()));
                }
                Op::Reset => o.connection_reset(),
                Op::NotSent => {
                    let ids: Vec<String> = last.drain(..).map(|(id, _, _)| id).collect();
                    o.not_sent(&ids);
                }
            }
        }
        // Finally everything goes through.
        o.connection_reset();
        let rest: Vec<PushResult> = o
            .plan(&mut r, &limits)
            .pushes
            .into_iter()
            .flatten()
            .map(|u| store(&u.client_update_id, &u.object_id, &u.payload, &mut seq, &mut stored, &mut log))
            .collect();
        o.on_ack(&mut r, &rest, true);
        prop_assert!(r.pending.is_empty());
        // Another client applying the server's log sees the same texts.
        let mut docs: BTreeMap<String, NoteDoc> = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for id in &log {
            prop_assert!(seen.insert(id.clone()));
            let (obj, ct) = &stored[id];
            let plain = r.decrypt_object(Purpose::Update, obj, ct).unwrap();
            docs.entry(obj.clone()).or_default().apply_update(&plain).unwrap();
        }
        for (id, d) in &r.notes {
            let theirs = docs.get(id).map(|d| d.text()).unwrap_or_default();
            prop_assert_eq!(theirs, d.text());
        }
    }
}

/// What the server shows as someone's post-quantum keys, step by step.
#[derive(Debug, Clone, Copy)]
enum Shown {
    /// Theirs.
    Theirs,
    /// Others, though vouched for by their account key (a server, or a
    /// forger of Ed25519, swapping them).
    Others,
    /// Signed by someone else.
    Invalid,
    /// None.
    Nothing,
    /// Left out of what the app checks (a server's answer missing them,
    /// or the app's own mistake) while still sealed a key.
    Omitted,
    /// An older copy of the synced settings, from before anything was
    /// pinned, comes in (`keep_known`).
    OlderSettings,
}

struct People {
    account: notekpr_core::keys::AccountSecret,
    theirs: notekpr_core::protocol::AccountPqKeys,
    others: notekpr_core::protocol::AccountPqKeys,
    invalid: notekpr_core::protocol::AccountPqKeys,
}

/// Made once: ML-DSA signing is slow without optimizations.
fn people() -> &'static People {
    use notekpr_core::keys::{self, AccountSecret};
    use notekpr_core::protocol::AccountPqKeys;
    static P: std::sync::OnceLock<People> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let account = AccountSecret::generate();
        let theirs = AccountPqKeys::new("bob", account.sign_pq_keys("bob"));
        let mallory = AccountSecret::generate();
        let mut others = mallory.sign_pq_keys("bob");
        others.ml_dsa_by_ed25519 = account
            .sign(&keys::ml_dsa_key_statement(
                "bob",
                &others.keys.ml_dsa_public,
            ))
            .to_vec();
        others.kem_by_ed25519 = account
            .sign(&keys::account_kem_statement(
                "bob",
                notekpr_core::crypto::KEM_SUITE,
                &others.keys.kem_public,
            ))
            .to_vec();
        let invalid = AccountPqKeys::new("bob", mallory.sign_pq_keys("bob"));
        People {
            account,
            theirs,
            others: AccountPqKeys::new("bob", others),
            invalid,
        }
    })
}

fn shown() -> impl Strategy<Value = Shown> {
    prop_oneof![
        Just(Shown::Theirs),
        Just(Shown::Others),
        Just(Shown::Invalid),
        Just(Shown::Nothing),
        Just(Shown::Omitted),
        Just(Shown::OlderSettings),
    ]
}

proptest! {
    // An eighth of the cases: each step checks ML-DSA signatures, slow
    // without optimizations.
    #![proptest_config(ProptestConfig::with_cases(cases().div_ceil(8)))]

    /// Whatever the server shows, step after step: once someone's keys are
    /// pinned, keys are sealed to them only with those keys — never with
    /// X25519 alone, never with others; before, with X25519 (or not at all,
    /// to keys that don't verify).
    #[test]
    fn pinned_post_quantum_keys_hold(steps in prop::collection::vec(shown(), 1..20)) {
        use notekpr_core::keys::Recipient;
        use notekpr_sync::{members, pq};
        let p = people();
        let account = p.account.public();
        let mut pins = BTreeMap::new();
        let mut pinned: Option<Vec<u8>> = None;
        for s in steps {
            let keys = match s {
                Shown::Theirs => Some(&p.theirs),
                Shown::Others => Some(&p.others),
                Shown::Invalid => Some(&p.invalid),
                Shown::Nothing | Shown::Omitted => None,
                Shown::OlderSettings => {
                    let mut older = BTreeMap::new();
                    members::keep_known(&mut older, &pins);
                    pins = older;
                    continue;
                }
            };
            let people = match s {
                Shown::Omitted => vec![],
                _ => vec![("bob", &account, keys, None)],
            };
            let (kem, _) = pq::kem_keys(&mut pins, people);
            if pinned.is_none() && pins.contains_key("bob") {
                pinned = Some(keys.unwrap().kem_public.clone());
            }
            let x = [0u8; 32];
            match (&pinned, kem.recipient("bob", &x)) {
                (None, Ok(Recipient::X25519(_))) => {}
                // Keys that don't verify are refused, pinned or not: no
                // server shows those but one tampering with them.
                (None, Err(_)) if matches!(s, Shown::Invalid) => {}
                (Some(k), Ok(Recipient::Kem(used))) => prop_assert_eq!(used, k.as_slice()),
                (Some(_), Err(_)) => {}
                (p, r) => prop_assert!(false, "pinned {:?}, sealed to {:?}", p.is_some(), r),
            }
        }
    }
}
