//! Post-quantum signatures in the CLI (#79; docs/protocol.md §4.1, §5.2):
//! new vaults start their log with the creator's keys, people join with
//! theirs, an owner's app writes down everyone's in a vault from before
//! (its own first), and a log giving someone other keys than pinned is
//! refused.

use notekpr_cli::manage;
use notekpr_core::memberlog::LogBody;
use notekpr_core::protocol::*;

use crate::common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_vault_starts_with_keys_and_people_join_with_theirs() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let bob = login(&srv, "bob").await;
    manage::create_vault(&alice, "Family").await.unwrap();
    let h = hub(&alice).await;
    let vault = h.resolve("Family").await.unwrap();
    share(&alice, &vault, "bob", Role::Editor, false)
        .await
        .unwrap();
    let vid = vault.lock().await.id().to_string();
    let log: MemberLogResponse = alice.api.get(&format!("/vaults/{vid}/log")).await.unwrap();
    // Every entry with both halves; Alice's keys from `create`, Bob's in
    // the entry that adds him.
    assert!(log.entries.iter().all(|e| e.pq_signature.is_some()));
    match &log.entries[0].body {
        LogBody::Create { owner, .. } => {
            assert_eq!(owner.pq, Some(alice.account().pq_public()))
        }
        other => panic!("expected create, got {other:?}"),
    }
    let added = log
        .entries
        .iter()
        .find_map(|e| match &e.body {
            LogBody::Add { member } if member.user_id == bob.user_id => Some(member),
            _ => None,
        })
        .expect("bob added");
    assert_eq!(added.pq, Some(bob.account().pq_public()));
    // Bob's app takes the log, and pins Alice's keys from it.
    let binfo = bob.api.vault(&vid).await.unwrap();
    let bv = bob.open_vault(&binfo).await.unwrap();
    assert!(bv.log.has_log());
    let pinned = bob.profiles.update(|p| p.pq_pins.clone()).unwrap();
    assert_eq!(
        pinned.get(&alice.user_id),
        Some(&alice.account().pq_public().pin())
    );
}

/// A log that gives someone other post-quantum keys than the ones pinned
/// for them (what a server would show once it can forge Ed25519): refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_log_giving_other_keys_than_pinned_is_refused() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let bob = login(&srv, "bob").await;
    manage::create_vault(&alice, "Family").await.unwrap();
    let h = hub(&alice).await;
    let vault = h.resolve("Family").await.unwrap();
    share(&alice, &vault, "bob", Role::Editor, false)
        .await
        .unwrap();
    let vid = vault.lock().await.id().to_string();
    // Bob's app had pinned other keys for Alice.
    let other = notekpr_core::keys::AccountSecret::generate().pq_public();
    bob.profiles
        .update(|p| p.pq_pins.insert(alice.user_id.clone(), other.pin()))
        .unwrap();
    let binfo = bob.api.vault(&vid).await.unwrap();
    let Err(e) = bob.open_vault(&binfo).await else {
        panic!("a log with other keys than pinned, taken");
    };
    let e = e.to_string();
    assert!(e.contains("SECURITY") && e.contains("post-quantum"), "{e}");
}

/// Someone from before who has no post-quantum keys (their apps never
/// upgraded): once the log has the owner's keys, they're made an owner only
/// once theirs are there, and the app says so plainly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_without_keys_is_made_an_owner_only_once_they_have_them() {
    use notekpr_cli::account::{self, Adopt};
    use notekpr_cli::api::{Api, Credentials};
    use notekpr_cli::session::Session;
    use notekpr_core::engine::{self, KemKeys, VaultMeta};
    use zeroize::Zeroizing;

    let srv = start().await;
    let alice = login(&srv, "alice").await;
    // Bob's account, made without post-quantum keys, in a profile that
    // never upgrades it.
    let s = Api::new(&srv.url, Credentials::None)
        .unwrap()
        .dev_login("bob")
        .await
        .unwrap();
    let api = Api::new(&srv.url, Credentials::Session(s.token.clone())).unwrap();
    let b = engine::bootstrap_account(&s.user.id, "old browser", false).unwrap();
    api.put::<_, ()>("/me/account-key", &b.request)
        .await
        .unwrap();
    let dirs = srv.dirs("bob");
    account::adopt(
        &dirs,
        "bob",
        Adopt {
            server: srv.url.clone(),
            user_id: s.user.id.clone(),
            display_name: "bob".into(),
            device_id: b.device_id.clone(),
            device_name: Some("old browser".into()),
            device_secret: Zeroizing::new(b.device.secret),
            device_kem_seed: None,
            account_public: b.account.public(),
            token: s.token,
            expires_at: s.expires_at,
        },
    )
    .await
    .unwrap();
    let bob = std::sync::Arc::new(Session::open(&dirs, "bob").unwrap());

    // Alice's vault from before the log, Bob a member of it.
    let (mut req, ring) = engine::new_vault(
        alice.account(),
        &alice.user_id,
        &VaultMeta::named("Old"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    req.log_entry = None;
    req.signed_from_start = None;
    let info: VaultInfo = alice.api.post("/vaults", &req).await.unwrap();
    let vid = info.id.clone();
    // Invited, and accepted as Bob's app from before does: Ed25519 alone.
    let address = format!("bob@{DEV_EMAIL_DOMAIN}");
    let req = notekpr_sync::members::invitation(
        alice.account(),
        &alice.user_id,
        &vid,
        None,
        notekpr_core::invitation::Invitee::Email(&address),
        Role::Editor,
        false,
        notekpr_core::now_ms(),
        false,
    )
    .unwrap();
    let sent: SentInvitation = alice
        .api
        .post(&format!("/vaults/{vid}/invitations"), &req)
        .await
        .unwrap();
    let list: InvitationsResponse = bob.api.get("/invitations").await.unwrap();
    let received = list.received.iter().find(|i| i.id == sent.id).unwrap();
    let signature = notekpr_core::invitation::sign_acceptance(
        &b.account,
        &received.terms().unwrap(),
        &bob.user_id,
    );
    bob.api
        .post::<_, ()>(
            &format!("/invitations/{}/accept", sent.id),
            &AcceptInvitationRequest {
                signature,
                pq_signature: None,
            },
        )
        .await
        .unwrap();
    let list: InvitationsResponse = alice.api.get("/invitations").await.unwrap();
    let bob_user = list
        .sent
        .iter()
        .find(|i| i.id == sent.id)
        .and_then(|i| i.accepted.clone())
        .unwrap()
        .user;
    let invited = sent.id.clone();
    let _: MemberInfo = alice
        .api
        .post(
            &format!("/vaults/{vid}/members"),
            &AddMemberRequest {
                user_id: bob.user_id.clone(),
                role: Role::Editor,
                key_envelope: Some(
                    engine::share_envelope(&ring, &bob_user, &KemKeys::none()).unwrap(),
                ),
                log_entry: None,
                invitation_id: Some(invited),
            },
        )
        .await
        .unwrap();
    // Alice's app starts the log, with her keys; Bob has none to write down.
    let h = hub(&alice).await;
    let vault = h.resolve("Old").await.unwrap();
    {
        let v = vault.lock().await;
        let s = v.log.state.as_ref().unwrap();
        assert_eq!(s.pq(&alice.user_id), Some(&alice.account().pq_public()));
        assert_eq!(s.pq(&bob.user_id), None);
    }
    let bob_ref = format!("bob@{DEV_EMAIL_DOMAIN}");
    let Err(e) = manage::share(&alice, &vault, &bob_ref, Role::Owner, false).await else {
        panic!("made an owner without keys");
    };
    let e = e.to_string();
    assert!(e.contains("up-to-date notekpr"), "{e}");
    // Once Bob's app publishes them, Alice's writes them down and makes him
    // an owner.
    let keys = AccountPqKeys::new(&bob.user_id, b.account.sign_pq_keys(&bob.user_id));
    bob.api.put::<_, ()>("/me/pq-keys", &keys).await.unwrap();
    if manage::share(&alice, &vault, &bob_ref, Role::Owner, false)
        .await
        .is_err()
    {
        panic!("not made an owner with keys");
    }
    let v = vault.lock().await;
    let s = v.log.state.as_ref().unwrap();
    assert!(s.is_owner(&bob.user_id));
    assert_eq!(s.pq(&bob.user_id), Some(&b.account.pq_public()));
}

/// Accepting someone's changed account key pins their new post-quantum
/// keys, replacing the old pin in the person's synced settings too, where
/// their other apps take it from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replaced_pin_reaches_the_synced_settings() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let bob = login(&srv, "bob").await;
    manage::create_vault(&alice, "Family").await.unwrap();
    let h = hub(&alice).await;
    let vault = h.resolve("Family").await.unwrap();
    share(&alice, &vault, "bob", Role::Editor, false)
        .await
        .unwrap();
    // Alice's apps had pinned other keys for Bob (his, before a reset).
    let old = notekpr_core::keys::AccountSecret::generate()
        .pq_public()
        .pin();
    let bid = bob.user_id.clone();
    notekpr_cli::prefs::update(&alice, |p| {
        p.insert(
            "pq_pins".into(),
            serde_json::json!({ bid.clone(): old.clone() }),
        );
        true
    })
    .await
    .unwrap();
    alice
        .profiles
        .update(|p| p.pq_pins.insert(bob.user_id.clone(), old.clone()))
        .unwrap();
    let me: MeResponse = bob.api.get("/me").await.unwrap();
    let bob_user = PublicUser {
        id: bob.user_id.clone(),
        display_name: "bob".into(),
        email: None,
        kind: PrincipalKind::Human,
        account_key: me.account_key,
    };
    alice.repin_pq(&bob_user).await.unwrap();
    let new = bob.account().pq_public().pin();
    let (fields, _) = notekpr_cli::prefs::read(&alice).await.unwrap();
    assert_eq!(fields["pq_pins"][&bob.user_id], serde_json::json!(new));
    let local = alice.profiles.update(|p| p.pq_pins.clone()).unwrap();
    assert_eq!(local.get(&bob.user_id), Some(&new));
}

/// Someone a single note is shared with checks the post-quantum keys the
/// owner proof gives against the ones their apps pinned: other ones, and
/// the note isn't used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shared_notes_proof_with_other_keys_than_pinned_is_refused() {
    use notekpr_cli::{note_shares, ops};
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let rita = login(&srv, "rita").await;
    manage::create_vault(&alice, "Family").await.unwrap();
    let h = hub(&alice).await;
    ops::put_document(&h, "Family", "Trip.md", "Pack sunscreen\n", None)
        .await
        .unwrap();
    let vault = h.resolve("Family").await.unwrap();
    share_note(&alice, &vault, "Trip", "rita", Role::Viewer, false)
        .await
        .unwrap();
    let (_, text) = note_shares::read_shared(&rita, "Trip").await.unwrap();
    assert_eq!(text, "Pack sunscreen\n");
    let pinned = rita.profiles.update(|p| p.pq_pins.clone()).unwrap();
    assert_eq!(
        pinned.get(&alice.user_id),
        Some(&alice.account().pq_public().pin())
    );
    // Rita's app had pinned other keys for Alice.
    let other = notekpr_core::keys::AccountSecret::generate()
        .pq_public()
        .pin();
    rita.profiles
        .update(|p| p.pq_pins.insert(alice.user_id.clone(), other))
        .unwrap();
    // Its key isn't used: the note can't be read, nor even named.
    assert!(note_shares::read_shared(&rita, "Trip").await.is_err());
    let list = note_shares::shared_with_me(&rita).await.unwrap();
    assert_eq!(list[0].title, "(key not available yet)");
}

/// Our invitations' second halves are added only to those made before one
/// of our apps first saw the server take hybrid signatures: one without its
/// second half from since isn't ours (the server's word, once it can forge
/// Ed25519), and signing it would complete the forgery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_invitations_from_before_get_their_second_half() {
    use notekpr_cli::invitations;
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    login(&srv, "bob").await;
    let v = manage::create_vault(&alice, "Family").await.unwrap();
    let vid = v.replica.id.clone();
    // An invitation signed with Ed25519 alone (as a forgery would be).
    let address = format!("bob@{DEV_EMAIL_DOMAIN}");
    let req = notekpr_sync::members::invitation(
        alice.account(),
        &alice.user_id,
        &vid,
        None,
        notekpr_core::invitation::Invitee::Email(&address),
        Role::Editor,
        false,
        notekpr_core::now_ms(),
        false,
    )
    .unwrap();
    let sent: SentInvitation = alice
        .api
        .post(&format!("/vaults/{vid}/invitations"), &req)
        .await
        .unwrap();
    let seen_at = |at: i64| {
        alice
            .profiles
            .update(|p| {
                p.hybrid_seen_at = at;
                p.synced_trust.hybrid_seen_at = at;
            })
            .unwrap();
    };
    let half = || async {
        let list: InvitationsResponse = alice.api.get("/invitations").await.unwrap();
        list.sent
            .iter()
            .find(|i| i.id == sent.id)
            .unwrap()
            .pq_signature
            .clone()
    };
    // Made after our apps saw them: left alone.
    seen_at(sent.created_at - 1);
    let list = invitations::list(&alice).await.unwrap();
    assert!(!invitations::add_pq_halves(&alice, &list).await.unwrap());
    assert!(half().await.is_none());
    // Made before: ours, signed.
    seen_at(sent.created_at + 1);
    assert!(invitations::add_pq_halves(&alice, &list).await.unwrap());
    assert!(half().await.is_some());
}

/// Once the server has the account's post-quantum keys, its device
/// approvals and recovery updates carry both halves, which the server
/// checks (#79): a new recovery key, a device unlocked with it, and one
/// approved from another. An account without published keys signs with
/// Ed25519 alone, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn devices_and_recovery_keys_are_signed_with_both_halves() {
    use notekpr_cli::account::{self, LoginOptions};
    use notekpr_cli::api::{Api, Credentials};
    use notekpr_core::engine;
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    assert!(alice.pq_published().await.unwrap());
    let recovery_key = manage::rotate_recovery(&alice).await.unwrap();
    let opts = LoginOptions {
        server: srv.url.clone(),
        dev_user: Some("alice".into()),
        device_name: Some("laptop".into()),
        recovery_key: Some(recovery_key),
        approval_timeout: Some(std::time::Duration::from_secs(1)),
        ..Default::default()
    };
    account::login(&srv.dirs("alice-laptop"), "alice", opts)
        .await
        .unwrap();
    let s = Api::new(&srv.url, Credentials::None)
        .unwrap()
        .dev_login("alice")
        .await
        .unwrap();
    let phone = Api::new(&srv.url, Credentials::Session(s.token)).unwrap();
    let (_, reg) = engine::new_device("phone", true);
    phone.post::<_, ()>("/devices", &reg).await.unwrap();
    let devices: Vec<DeviceInfo> = alice.api.get("/devices").await.unwrap();
    let pending = devices.iter().find(|d| d.id == reg.device_id).unwrap();
    manage::approve_device(&alice, pending).await.unwrap();
    let devices: Vec<DeviceInfo> = alice.api.get("/devices").await.unwrap();
    assert_eq!(devices.len(), 3);
    assert!(devices.iter().all(|d| d.status == DeviceStatus::Active));
    // Each with its second half, as the server noted.
    assert_eq!(
        hybrid(&alice.api).await,
        [
            ("account.keys_created".to_string(), true),
            ("account.recovery_rotated".to_string(), true),
            ("device.activate".to_string(), true),
            ("device.activate".to_string(), true),
        ]
    );

    // An account from before, without published keys.
    let s = Api::new(&srv.url, Credentials::None)
        .unwrap()
        .dev_login("bob")
        .await
        .unwrap();
    let api = Api::new(&srv.url, Credentials::Session(s.token)).unwrap();
    let b = engine::bootstrap_account(&s.user.id, "old browser", false).unwrap();
    api.put::<_, ()>("/me/account-key", &b.request)
        .await
        .unwrap();
    assert!(
        !account::server_has_pq_keys(&api, &b.account, &s.user.id)
            .await
            .unwrap()
    );
    let (_, update) = engine::rotate_recovery(&b.account, &s.user.id, 1, false);
    api.put::<_, ()>("/me/recovery", &update).await.unwrap();
    assert_eq!(
        hybrid(&api).await,
        [
            ("account.keys_created".to_string(), false),
            ("account.recovery_rotated".to_string(), false),
        ]
    );
}

/// What the server noted for `api`'s account: each device approval, account
/// setup and recovery update, and whether it came with its second half.
async fn hybrid(api: &notekpr_cli::api::Api) -> Vec<(String, bool)> {
    let audit: Vec<AuditEntry> = api.get("/me/audit").await.unwrap();
    let mut seen: Vec<(String, bool)> = audit
        .into_iter()
        .filter(|e| {
            [
                "account.keys_created",
                "account.recovery_rotated",
                "device.activate",
                "device.upgrade",
            ]
            .contains(&e.action.as_str())
        })
        .map(|e| (e.action, e.details["hybrid"] == true))
        .collect();
    seen.sort();
    seen
}
