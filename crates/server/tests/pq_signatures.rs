//! Post-quantum signatures for who gets a key (#79; docs/protocol.md §4.1,
//! §5.1): the server takes hybrid signatures, says so, and runs the very
//! rules the apps verify a membership log with before it stores an entry —
//! so once the log has an owner's post-quantum keys, an entry signed with
//! Ed25519 alone in their name never gets in, and one put straight into the
//! database is refused by the apps.

use crate::common::*;
use notekpr_core::engine::{self, KemKeys, VaultMeta};
use notekpr_core::memberlog::{LogBody, LogEntry, LogError, LogMember, LogState};
use notekpr_core::protocol::*;
use reqwest::Method;

async fn publish(u: &User) {
    let keys = AccountPqKeys::new(&u.id, u.account.sign_pq_keys(&u.id));
    let _: () = u.api.put("/me/pq-keys", &keys).await;
}

/// `POST /vaults/{v}/log` with `entry`: the status.
async fn append(u: &User, v: &str, entry: &LogEntry) -> u16 {
    u.api
        .status(
            Method::POST,
            &format!("/vaults/{v}/log"),
            Some(&AppendLogRequest {
                entry: entry.clone(),
            }),
        )
        .await
}

/// The vault's log as `u`'s app verifies it (they made the vault).
async fn verified(u: &User, v: &str) -> Result<(Vec<LogEntry>, LogState), LogError> {
    let entries = u.member_log(v).await;
    let state = LogState::verify(v, &u.account.public(), &entries)?;
    Ok((entries, state))
}

/// `body`, signed by `u` as the next entry, with both halves or not.
async fn next(u: &User, v: &str, body: LogBody, hybrid: bool) -> LogEntry {
    let log = u.member_log(v).await;
    LogEntry::sign_as(&u.account, &u.id, v, log.last(), body, 2, hybrid)
}

fn pq_keys(u: &User, role: Role) -> LogBody {
    LogBody::PqKeys {
        member: LogMember::new(&u.id, role, &u.account.public())
            .with_pq(Some(u.account.pq_public())),
    }
}

#[tokio::test]
async fn the_server_says_it_takes_hybrid_signatures() {
    let srv = start().await;
    let info: ServerInfo = Api::new(&srv.base).get("/info").await;
    assert!(info.takes_hybrid());
    assert_eq!(info.hybrid_signatures, vec!["ML-DSA-87".to_string()]);
}

/// A vault from before: its owner writes down her own keys (signed with
/// both halves, by the keys it gives), then a member's; from there on, an
/// entry signed with Ed25519 alone in her name is refused.
#[tokio::test]
async fn once_the_log_has_an_owners_keys_ed25519_alone_is_refused() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    publish(&alice).await;
    publish(&bob).await;
    let v = alice.create_signed_vault("Team").await;
    // Bob joins as before: Alice has no keys in the log yet.
    let (invitation, _) = alice
        .invited_and_accepted(&v, None, &bob.id, Role::Editor)
        .await
        .unwrap();
    let add = next(
        &alice,
        &v,
        LogBody::Add {
            member: LogMember::new(&bob.id, Role::Editor, &bob.account.public()),
        },
        false,
    )
    .await;
    let req = AddMemberRequest {
        user_id: bob.id.clone(),
        role: Role::Editor,
        key_envelope: None,
        log_entry: Some(add),
        invitation_id: Some(invitation),
    };
    let _: MemberInfo = alice.api.post(&format!("/vaults/{v}/members"), &req).await;
    assert!(verified(&alice, &v).await.is_ok());

    // Her own keys with Ed25519 alone, or keys the server doesn't have
    // for her: refused.
    let ed_only = next(&alice, &v, pq_keys(&alice, Role::Owner), false).await;
    assert_eq!(append(&alice, &v, &ed_only).await, 400);
    let mallory = new_user(&srv.base, "mallory").await;
    let mut theirs = pq_keys(&alice, Role::Owner);
    if let LogBody::PqKeys { member } = &mut theirs {
        member.pq = Some(mallory.account.pq_public());
    }
    let mut entry = next(&alice, &v, theirs, true).await;
    // (Signed with the keys it gives: only the server's check stops it.)
    entry = LogEntry::sign_as(
        &mallory.account,
        &alice.id,
        &v,
        alice.member_log(&v).await.last(),
        entry.body,
        2,
        true,
    );
    assert_eq!(append(&alice, &v, &entry).await, 400);
    // As her app does it.
    let own = next(&alice, &v, pq_keys(&alice, Role::Owner), true).await;
    assert_eq!(append(&alice, &v, &own).await, 204);
    let (_, state) = verified(&alice, &v).await.unwrap();
    assert_eq!(state.pq(&alice.id), Some(&alice.account.pq_public()));

    // Now Ed25519 alone in her name is refused, both halves taken.
    let ed_only = next(&alice, &v, LogBody::RequireSigned { from_seq: 0 }, false).await;
    assert_eq!(append(&alice, &v, &ed_only).await, 400);
    let hybrid = next(&alice, &v, LogBody::RequireSigned { from_seq: 0 }, true).await;
    assert_eq!(append(&alice, &v, &hybrid).await, 204);

    // Someone who isn't an owner writes down nobody's keys.
    let by_bob = LogEntry::sign_as(
        &bob.account,
        &bob.id,
        &v,
        alice.member_log(&v).await.last(),
        pq_keys(&bob, Role::Editor),
        2,
        true,
    );
    assert_ne!(append(&bob, &v, &by_bob).await, 204);
    // Bob's keys, by Alice: only the ones the server has for him.
    let mut wrong = pq_keys(&bob, Role::Editor);
    if let LogBody::PqKeys { member } = &mut wrong {
        member.pq = Some(mallory.account.pq_public());
    }
    let wrong = next(&alice, &v, wrong, true).await;
    assert_eq!(append(&alice, &v, &wrong).await, 400);
    let bobs = next(&alice, &v, pq_keys(&bob, Role::Editor), true).await;
    assert_eq!(append(&alice, &v, &bobs).await, 204);
    // Nor in someone added, or a note shared with them.
    let carol = new_user(&srv.base, "carol").await;
    publish(&carol).await;
    let (invitation, _) = alice
        .invited_and_accepted(&v, None, &carol.id, Role::Viewer)
        .await
        .unwrap();
    let carols = |pq| LogMember::new(&carol.id, Role::Viewer, &carol.account.public()).with_pq(pq);
    for pq in [
        Some(mallory.account.pq_public()),
        Some(carol.account.pq_public()),
    ] {
        let ok = pq == Some(carol.account.pq_public());
        let add = next(&alice, &v, LogBody::Add { member: carols(pq) }, true).await;
        let req = AddMemberRequest {
            user_id: carol.id.clone(),
            role: Role::Viewer,
            key_envelope: None,
            log_entry: Some(add),
            invitation_id: Some(invitation.clone()),
        };
        let st = alice
            .api
            .status(Method::POST, &format!("/vaults/{v}/members"), Some(&req))
            .await;
        assert_eq!(st, if ok { 201 } else { 400 }, "{ok}");
    }
    let (_, state) = verified(&alice, &v).await.unwrap();
    assert_eq!(state.pq(&bob.id), Some(&bob.account.pq_public()));

    // A forged entry put straight into the database: the apps refuse the
    // log.
    let forged = next(&alice, &v, LogBody::RequireSigned { from_seq: 1 }, false).await;
    sqlx::query(
        "INSERT INTO member_log (vault_id, seq, entry, hash, created_at) VALUES (?, ?, ?, ?, 0)",
    )
    .bind(&v)
    .bind(forged.seq as i64)
    .bind(serde_json::to_string(&forged).unwrap())
    .bind(forged.hash().to_vec())
    .execute(&srv.state.db)
    .await
    .unwrap();
    assert_eq!(
        verified(&alice, &v).await.err(),
        Some(LogError::BadSignature(forged.seq))
    );
    // And the server adds nothing more to a log that doesn't verify.
    let after = next(&alice, &v, LogBody::RequireSigned { from_seq: 0 }, true).await;
    assert_eq!(append(&alice, &v, &after).await, 409);
}

/// A vault made with post-quantum keys: the log starts with them, and the
/// server checks they're the account's.
#[tokio::test]
async fn a_vault_starts_its_log_with_its_creators_keys() {
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
    let meta = VaultMeta::named("New");
    // Keys the server doesn't have for her yet: refused.
    let (req, _) =
        engine::new_vault(&alice.account, &alice.id, &meta, 1, &KemKeys::none(), true).unwrap();
    assert_eq!(
        alice.api.status(Method::POST, "/vaults", Some(&req)).await,
        400
    );
    publish(&alice).await;
    let (req, _) =
        engine::new_vault(&alice.account, &alice.id, &meta, 1, &KemKeys::none(), true).unwrap();
    let _: VaultInfo = alice.api.post("/vaults", &req).await;
    let (entries, s) = verified(&alice, &req.id).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.pq_signature.is_some()));
    assert_eq!(s.pq(&alice.id), Some(&alice.account.pq_public()));
    assert_eq!(s.signed_from, Some(0));
    // With its second entry signed with Ed25519 alone: refused.
    let (mut req, _) =
        engine::new_vault(&alice.account, &alice.id, &meta, 1, &KemKeys::none(), true).unwrap();
    let first = req.log_entry.clone().unwrap();
    req.signed_from_start = Some(LogEntry::sign(
        &alice.account,
        &alice.id,
        &req.id,
        Some(&first),
        LogBody::RequireSigned { from_seq: 0 },
        1,
    ));
    assert_eq!(
        alice.api.status(Method::POST, "/vaults", Some(&req)).await,
        400
    );
}

/// How long checking a long log takes: 200 entries, each signed with both
/// halves (docs/protocol.md §5.1). `cargo test -p notekpr-server --test
/// server --release pq_signatures::a_long -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn a_long_hybrid_log_is_checked_in_time() {
    use notekpr_core::keys::{AccountSecret, VaultKey};
    use notekpr_core::memberlog::key_commitment;
    let alice = AccountSecret::generate();
    let v = "v";
    let mut log = vec![LogEntry::sign_hybrid(
        &alice,
        "alice",
        v,
        None,
        LogBody::Create {
            owner: LogMember::new("alice", Role::Owner, &alice.public())
                .with_pq(Some(alice.pq_public())),
            key_commit: key_commitment(v, 1, &VaultKey::generate()),
        },
        1,
    )];
    for epoch in 2..=200 {
        let body = LogBody::Rotate {
            epoch,
            key_commit: key_commitment(v, epoch, &VaultKey::generate()),
        };
        let e = LogEntry::sign_hybrid(&alice, "alice", v, log.last(), body, 2);
        log.push(e);
    }
    let json = serde_json::to_string(&log).unwrap();
    let start = std::time::Instant::now();
    let read: Vec<LogEntry> = serde_json::from_str(&json).unwrap();
    LogState::verify(v, &alice.public(), &read).unwrap();
    println!(
        "200 hybrid entries, {} KB of JSON: read and verified in {:?}",
        json.len() / 1024,
        start.elapsed()
    );
}

/// An export whose logs have post-quantum keys says so in its format, and a
/// recovery checks those keys against the ones the person's apps pinned.
#[tokio::test]
async fn an_export_with_keys_in_its_logs_is_checked_against_pins() {
    use notekpr_core::recover::{self, Known};
    let srv = start().await;
    let bob = new_user(&srv.base, "bob").await;
    publish(&bob).await;
    let (req, _) = engine::new_vault(
        &bob.account,
        &bob.id,
        &VaultMeta::named("Bob's"),
        1,
        &KemKeys::none(),
        true,
    )
    .unwrap();
    let _: VaultInfo = bob.api.post("/vaults", &req).await;
    let export: EncryptedExport = bob.api.get("/me/export").await;
    assert_eq!(export.format, EXPORT_FORMAT_PQ);
    let got = recover::decrypt_export_with(&bob.account, &export, &Known::default());
    assert!(!got[0].name.ends_with(recover::UNCHECKED), "{:?}", got[0]);

    // A log that gives Bob other post-quantum keys than his own (one a
    // server could make once it can forge Ed25519): refused.
    let mut known = Known::default();
    known
        .pins
        .insert(bob.id.clone(), bob.account.public().fingerprint());
    let mallory = new_user(&srv.base, "mallory").await;
    let mut forged = export.clone();
    let LogBody::Create { owner, key_commit } = req.log_entry.unwrap().body else {
        unreachable!()
    };
    let body = LogBody::Create {
        owner: owner.with_pq(Some(mallory.account.pq_public())),
        key_commit,
    };
    // Ed25519 as Bob (forged), ML-DSA by the keys it gives.
    let mut e = LogEntry::sign_hybrid(&mallory.account, &bob.id, &req.id, None, body, 1);
    e.signature = LogEntry::sign(&bob.account, &bob.id, &req.id, None, e.body.clone(), 1).signature;
    forged.vaults[0].member_log = vec![e];
    let got = recover::decrypt_export_with(&bob.account, &forged, &known);
    assert!(got[0].name.ends_with(recover::UNCHECKED), "{:?}", got[0]);
    assert!(
        got[0].problems.iter().any(|p| p.contains("post-quantum")),
        "{:?}",
        got[0].problems
    );
}

/// A note-key grant's second half (#79): the server stores it beside the
/// first and gives it to the person the note is shared with, refuses one of
/// the wrong size, says whether each grant has one, and drops it when the
/// grant is signed again without.
#[tokio::test]
async fn grants_keep_their_second_half() {
    use notekpr_core::engine;
    use notekpr_core::memberlog;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let rita = new_user(&srv.base, "rita").await;
    let v = alice.create_vault("Home").await;
    let ring = share_note(&alice, &v, "n1", &rita).await;
    let (epoch, key) = ring.current().unwrap();
    let both = memberlog::sign_note_grant_hybrid(&alice.account, &v, "n1", &rita.id, epoch, key);
    let path = format!("/vaults/{v}/objects/n1/keys/signatures");
    let grant = |pq: Option<Vec<u8>>| SignGrantsRequest {
        grants: vec![GrantSignature {
            user_id: rita.id.clone(),
            epoch,
            signature: both.signature.clone(),
            pq_signature: pq,
        }],
    };
    let shares = || async {
        let s: Vec<ObjectShareInfo> = alice
            .api
            .get(&format!("/vaults/{v}/objects/n1/shares"))
            .await;
        s[0].clone()
    };
    assert!(!shares().await.key_pq_signed);
    // The wrong size: refused.
    let mut short = both.pq_signature.clone();
    short.pop();
    assert_eq!(
        alice
            .api
            .status(Method::PUT, &path, Some(&grant(Some(short))))
            .await,
        400
    );
    let _: () = alice
        .api
        .put(&path, &grant(Some(both.pq_signature.clone())))
        .await;
    let s = shares().await;
    assert!(s.key_signed && s.key_pq_signed);
    // Rita gets both halves, which check out with Alice's keys.
    let keys: ObjectKeysResponse = rita.api.get(&format!("/vaults/{v}/objects/n1/keys")).await;
    let pq = alice.account.pq_public();
    let got = engine::object_keyring_for_recipient(
        &rita.account,
        &rita.id,
        &v,
        &keys,
        Some((&alice.account.public(), Some(&pq))),
    )
    .unwrap();
    assert_eq!(got.get(epoch).unwrap().0, key.0);
    // Signed again without: gone, and the grant no longer counts where the
    // owner's keys are known.
    let _: () = alice.api.put(&path, &grant(None)).await;
    assert!(!shares().await.key_pq_signed);
    let keys: ObjectKeysResponse = rita.api.get(&format!("/vaults/{v}/objects/n1/keys")).await;
    assert!(keys.envelopes.iter().all(|e| e.pq_signature.is_none()));
    assert!(
        engine::object_keyring_for_recipient(
            &rita.account,
            &rita.id,
            &v,
            &keys,
            Some((&alice.account.public(), Some(&pq))),
        )
        .is_err()
    );
}

/// Invitations' second halves (#79): checked against the signer's stored
/// keys as they come, shown to the owners and the person invited, and added
/// later to ones from before only by whoever signed them.
#[tokio::test]
async fn invitations_carry_their_second_halves() {
    use notekpr_core::invitation::{self, Invitee};
    use notekpr_core::random_id;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Team").await;
    let address = format!("bob@{DEV_EMAIL_DOMAIN}");
    let made = |id: &str| {
        let created_at = notekpr_core::now_ms();
        let terms = invitation_terms(
            id,
            &v,
            None,
            &alice.id,
            Invitee::Email(&address),
            &Role::Editor,
            created_at,
        );
        (created_at, invitation::sign_hybrid(&alice.account, &terms))
    };
    let request = |id: &str, created_at, sig: &notekpr_core::keys::HybridSignature, pq| {
        CreateInvitationRequest {
            id: id.to_string(),
            object_id: None,
            user_id: None,
            email: Some(address.clone()),
            role: Role::Editor,
            created_at,
            signature: sig.signature.clone(),
            with_comments: false,
            pq_signature: pq,
        }
    };
    let invitations = format!("/vaults/{v}/invitations");
    // A second half before Alice published her keys: refused.
    let id = random_id();
    let (at, sig) = made(&id);
    let req = request(&id, at, &sig, Some(sig.pq_signature.clone()));
    assert_eq!(
        alice
            .api
            .status(Method::POST, &invitations, Some(&req))
            .await,
        400
    );
    publish(&alice).await;
    publish(&bob).await;
    // One that doesn't verify: refused; the real one: kept and shown.
    let mut bad = req.clone();
    bad.pq_signature.as_mut().unwrap()[9] ^= 1;
    assert_eq!(
        alice
            .api
            .status(Method::POST, &invitations, Some(&bad))
            .await,
        400
    );
    let sent: SentInvitation = alice.api.post(&invitations, &req).await;
    assert_eq!(sent.pq_signature, Some(sig.pq_signature.clone()));
    let list: InvitationsResponse = bob.api.get("/invitations").await;
    let received = list.received.iter().find(|i| i.id == id).unwrap();
    assert_eq!(received.pq_signature, Some(sig.pq_signature.clone()));
    assert!(
        received
            .verified_inviter(Some(&alice.account.pq_public()))
            .is_some()
    );
    // Bob accepts with both halves.
    let terms = received.terms().unwrap();
    let acc = invitation::sign_acceptance_hybrid(&bob.account, &terms, &bob.id);
    let accept = format!("/invitations/{id}/accept");
    let mut wrong = AcceptInvitationRequest {
        signature: acc.signature.clone(),
        pq_signature: Some(sig.pq_signature.clone()),
    };
    assert_eq!(
        bob.api.status(Method::POST, &accept, Some(&wrong)).await,
        400
    );
    wrong.pq_signature = Some(acc.pq_signature.clone());
    let _: () = bob.api.post(&accept, &wrong).await;
    let list: InvitationsResponse = alice.api.get("/invitations").await;
    let a = list.sent.iter().find(|i| i.id == id).unwrap();
    assert_eq!(
        a.accepted.as_ref().unwrap().pq_signature,
        Some(acc.pq_signature.clone())
    );
    let list: InvitationsResponse = bob.api.get("/invitations").await;
    assert!(list.received.iter().any(|i| i.id == id && i.acceptance_pq));

    // One from before (Ed25519 alone), to Carol, accepted the same way:
    // the second halves added later, each only by whoever signed it, and
    // checked.
    publish(&carol).await;
    let dave = new_user(&srv.base, "dave").await;
    let id2 = random_id();
    let carols = format!("carol@{DEV_EMAIL_DOMAIN}");
    let at2 = notekpr_core::now_ms();
    let terms2 = invitation_terms(
        &id2,
        &v,
        None,
        &alice.id,
        Invitee::Email(&carols),
        &Role::Editor,
        at2,
    );
    let sig2 = invitation::sign_hybrid(&alice.account, &terms2);
    let _: SentInvitation = alice
        .api
        .post(
            &invitations,
            &CreateInvitationRequest {
                id: id2.clone(),
                object_id: None,
                user_id: None,
                email: Some(carols.clone()),
                role: Role::Editor,
                created_at: at2,
                signature: sig2.signature.clone(),
                with_comments: false,
                pq_signature: None,
            },
        )
        .await;
    let list: InvitationsResponse = carol.api.get("/invitations").await;
    let r2 = list.received.iter().find(|i| i.id == id2).unwrap().clone();
    assert!(r2.pq_signature.is_none());
    let t2 = r2.terms().unwrap();
    let _: () = carol
        .api
        .post(
            &format!("/invitations/{id2}/accept"),
            &AcceptInvitationRequest {
                signature: invitation::sign_acceptance(&carol.account, &t2, &carol.id),
                pq_signature: None,
            },
        )
        .await;
    let path = format!("/invitations/{id2}/pq-signature");
    let half = |pq: Vec<u8>| InvitationPqSignature { pq_signature: pq };
    // Not Dave's to add; not a half over something else.
    assert_eq!(
        dave.api
            .status(Method::PUT, &path, Some(&half(sig2.pq_signature.clone())))
            .await,
        404
    );
    assert_eq!(
        alice
            .api
            .status(Method::PUT, &path, Some(&half(sig.pq_signature.clone())))
            .await,
        400
    );
    let _: () = alice.api.put(&path, &half(sig2.pq_signature.clone())).await;
    let acc2 = invitation::sign_acceptance_hybrid(&carol.account, &t2, &carol.id);
    assert_eq!(
        carol
            .api
            .status(Method::PUT, &path, Some(&half(sig2.pq_signature.clone())))
            .await,
        400,
        "the invitation's half is not the acceptance's"
    );
    let _: () = carol.api.put(&path, &half(acc2.pq_signature.clone())).await;
    let list: InvitationsResponse = alice.api.get("/invitations").await;
    let s2 = list.sent.iter().find(|i| i.id == id2).unwrap();
    assert_eq!(s2.pq_signature, Some(sig2.pq_signature.clone()));
    assert_eq!(
        s2.accepted.as_ref().unwrap().pq_signature,
        Some(acc2.pq_signature)
    );
}

#[tokio::test]
async fn device_approvals_and_recovery_updates_carry_their_second_half() {
    use notekpr_core::keys::DeviceKey;
    use notekpr_core::random_id;
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
    let recovery =
        |version, hybrid| engine::rotate_recovery(&alice.account, &alice.id, version, hybrid).1;
    let put = |u: RecoveryUpdate| {
        let api = alice.api.clone();
        async move { api.status(Method::PUT, "/me/recovery", Some(&u)).await }
    };
    // A second half from an account without published keys: refused.
    assert_eq!(put(recovery(1, true)).await, 400);
    publish(&alice).await;

    // A recovery update: Ed25519 alone is still taken (#84); a second half
    // must be over the same update.
    assert_eq!(put(recovery(2, false)).await, 204);
    let mut forged = recovery(3, true);
    forged.pq_signature = recovery(3, true).pq_signature;
    assert_eq!(put(forged).await, 403);
    assert_eq!(put(recovery(4, true)).await, 204);

    // A new device's approval.
    let (api2, _) = dev_login(&srv.base, "alice").await;
    let dev2 = DeviceKey::generate();
    let dev2_id = random_id();
    let kem2 = dev2.kem_public().unwrap().to_vec();
    let _: () = api2
        .post(
            "/devices",
            &DeviceRegistration {
                device_id: dev2_id.clone(),
                name: "laptop".into(),
                enc_public: dev2.public.to_vec(),
                kem_public: Some(kem2.clone()),
            },
        )
        .await;
    let approve = |device_id: &str| {
        engine::approve_device(
            &alice.account,
            &alice.id,
            device_id,
            &dev2.public,
            Some(&kem2),
            true,
        )
        .unwrap()
    };
    let path = format!("/devices/{dev2_id}/activate");
    let mut forged = approve(&dev2_id);
    forged.pq_signature = approve("another").pq_signature;
    assert_eq!(
        alice.api.status(Method::POST, &path, Some(&forged)).await,
        403
    );
    let _: () = alice.api.post(&path, &approve(&dev2_id)).await;

    // A device's own upgrade.
    let path = format!("/devices/{}/kem", alice.device_id);
    let upgrade = || {
        engine::upgrade_device(
            &alice.account,
            &alice.id,
            &alice.device_id,
            &alice.device,
            true,
        )
        .unwrap()
    };
    let mut forged = upgrade();
    forged.pq_signature = Some(vec![0; notekpr_core::crypto::ML_DSA_SIGNATURE_LEN]);
    assert_eq!(
        alice.api.status(Method::PUT, &path, Some(&forged)).await,
        403
    );
    let _: () = alice.api.put(&path, &upgrade()).await;

    // The first device: checked with the keys that come with it.
    let (api, s) = dev_login(&srv.base, "erin").await;
    let b = engine::bootstrap_account(&s.user.id, "browser", true).unwrap();
    assert!(b.request.device.as_ref().unwrap().pq_signature.is_some());
    let mut without_keys = b.request.clone();
    without_keys.pq_keys = None;
    let mut forged = b.request.clone();
    forged.device.as_mut().unwrap().pq_signature =
        engine::bootstrap_account(&s.user.id, "browser", true)
            .unwrap()
            .request
            .device
            .unwrap()
            .pq_signature;
    for bad in [without_keys, forged] {
        assert_eq!(
            api.status(Method::PUT, "/me/account-key", Some(&bad)).await,
            400
        );
    }
    assert_eq!(
        api.status(Method::PUT, "/me/account-key", Some(&b.request))
            .await,
        204
    );
}
