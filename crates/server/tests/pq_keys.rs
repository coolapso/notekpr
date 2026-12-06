//! Post-quantum keys (#77, #78; docs/protocol.md §4.1):
//! accounts publish their KEM and ML-DSA keys once, people see them where
//! they see the account key, devices upgrade themselves, and everyone
//! replaces only their own boxes, which are then gone from the database
//! file.

use crate::common::*;
use notekpr_core::crypto::{self, HPKE_VERSION_KEM};
use notekpr_core::engine;
use notekpr_core::keys::{self, AccountSecret, DeviceKem, DeviceKey, Recipient};
use notekpr_core::memberlog;
use notekpr_core::protocol::*;
use notekpr_core::random_id;
use reqwest::Method;

fn pq_keys(u: &User) -> AccountPqKeys {
    AccountPqKeys::new(&u.id, u.account.sign_pq_keys(&u.id))
}

async fn publish(u: &User) {
    let _: () = u.api.put("/me/pq-keys", &pq_keys(u)).await;
}

async fn status<B: serde::Serialize>(u: &User, m: Method, path: &str, body: &B) -> u16 {
    u.api.status(m, path, Some(body)).await
}

/// `u`'s boxes of a vault's keys, every epoch, sealed again to their KEM key.
fn own_vault_boxes(u: &User, v: &str) -> OwnKeysRequest {
    let kem = u.account.pq_public().kem_public;
    let ring = u.ring(v);
    OwnKeysRequest {
        envelopes: ring
            .epochs()
            .map(|epoch| OwnKeyEnvelope {
                epoch,
                envelope: keys::wrap_vault_key(
                    ring.get(epoch).unwrap(),
                    v,
                    epoch,
                    &u.id,
                    Recipient::Kem(&kem),
                )
                .unwrap(),
            })
            .collect(),
    }
}

#[tokio::test]
async fn an_account_publishes_its_keys_once() {
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
    let none: Option<AccountPqKeys> = alice.api.get(&format!("/users/{}/pq-keys", alice.id)).await;
    assert!(none.is_none(), "none yet");
    publish(&alice).await;
    let got: AccountPqKeys = alice.api.get(&format!("/users/{}/pq-keys", alice.id)).await;
    assert_eq!(
        got.verify(&alice.account.public()).unwrap(),
        alice.account.pq_public()
    );
    // The same keys again (another of their apps; fresh ML-DSA signatures):
    // taken.
    publish(&alice).await;

    // Keys whose signatures don't verify with the account's Ed25519 key.
    let mallory = AccountSecret::generate();
    let theirs = AccountPqKeys::new(&alice.id, mallory.sign_pq_keys(&alice.id));
    assert_eq!(
        status(&alice, Method::PUT, "/me/pq-keys", &theirs).await,
        400
    );
    // Someone else's user id.
    let mut other = pq_keys(&alice);
    other.user_id = "someone".into();
    assert_eq!(
        status(&alice, Method::PUT, "/me/pq-keys", &other).await,
        400
    );
    // Other keys, though validly signed by the account (a server, or a
    // forger of Ed25519, can't replace them once they're in place).
    let mut forged = mallory.sign_pq_keys(&alice.id);
    let introduce = keys::ml_dsa_key_statement(&alice.id, &forged.keys.ml_dsa_public);
    forged.ml_dsa_by_ed25519 = alice.account.sign(&introduce).to_vec();
    let kem = keys::account_kem_statement(&alice.id, crypto::KEM_SUITE, &forged.keys.kem_public);
    forged.kem_by_ed25519 = alice.account.sign(&kem).to_vec();
    let forged = AccountPqKeys::new(&alice.id, forged);
    forged.verify(&alice.account.public()).unwrap();
    assert_eq!(
        status(&alice, Method::PUT, "/me/pq-keys", &forged).await,
        409
    );
    let still: AccountPqKeys = alice.api.get(&format!("/users/{}/pq-keys", alice.id)).await;
    assert_eq!(still.kem_public, got.kem_public);
}

#[tokio::test]
async fn keys_are_seen_where_the_account_key_is() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let dave = new_user(&srv.base, "dave").await;
    for u in [&alice, &bob, &carol] {
        publish(u).await;
    }
    let of = |id: &str| format!("/users/{id}/pq-keys");
    // Strangers see nothing, keys or not (dave has none).
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &of(&alice.id), None)
            .await,
        404
    );
    assert_eq!(
        alice
            .api
            .status::<()>(Method::GET, &of(&dave.id), None)
            .await,
        404
    );

    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    let o = random_id();
    share_note(&alice, &v, &o, &carol).await;
    // A member sees the others', someone a note is shared with the owner's.
    let seen: AccountPqKeys = bob.api.get(&of(&alice.id)).await;
    seen.verify(&alice.account.public()).unwrap();
    let _: AccountPqKeys = carol.api.get(&of(&alice.id)).await;

    // A vault's members' keys in one answer, for members only: never for
    // someone a single note is shared with.
    let members: Vec<AccountPqKeys> = bob.api.get(&format!("/vaults/{v}/pq-keys")).await;
    let mut ids: Vec<&str> = members.iter().map(|k| k.user_id.as_str()).collect();
    ids.sort();
    let mut want = vec![alice.id.as_str(), bob.id.as_str()];
    want.sort();
    assert_eq!(ids, want);
    for k in &members {
        let public = if k.user_id == alice.id { &alice } else { &bob };
        k.verify(&public.account.public()).unwrap();
    }
    for u in [&carol, &dave] {
        assert_eq!(
            u.api
                .status::<()>(Method::GET, &format!("/vaults/{v}/pq-keys"), None)
                .await,
            404
        );
    }
}

/// An owner's app adds whoever accepted an invitation, sealing them the
/// vault's key: it sees their keys from then on (other members don't).
#[tokio::test]
async fn owners_see_the_keys_of_whoever_accepted() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let erin = new_user(&srv.base, "erin").await;
    publish(&erin).await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    let of = format!("/users/{}/pq-keys", erin.id);
    assert_eq!(alice.api.status::<()>(Method::GET, &of, None).await, 404);

    let inv = alice
        .invite(&v, None, &format!("erin@{DEV_EMAIL_DOMAIN}"), Role::Viewer)
        .await
        .unwrap();
    // Not before they accepted.
    assert_eq!(alice.api.status::<()>(Method::GET, &of, None).await, 404);
    accept_as(&erin.api, &erin.account, &erin.id, &inv.id)
        .await
        .unwrap();
    let keys: AccountPqKeys = alice.api.get(&of).await;
    keys.verify(&erin.account.public()).unwrap();
    // A member who isn't an owner doesn't.
    assert_eq!(bob.api.status::<()>(Method::GET, &of, None).await, 404);
}

#[tokio::test]
async fn members_replace_only_their_own_boxes() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    alice.rotate(&v).await;
    bob.load_keys(&v).await.unwrap();
    let bobs_before: VaultKeysResponse = bob.api.get(&format!("/vaults/{v}/keys")).await;

    // Version 1 boxes aren't what this is for.
    let mut v1 = own_vault_boxes(&alice, &v);
    v1.envelopes[0].envelope = keys::wrap_vault_key(
        alice.ring(&v).get(1).unwrap(),
        &v,
        1,
        &alice.id,
        Recipient::X25519(&alice.account.public().enc_public),
    )
    .unwrap();
    let path = format!("/vaults/{v}/keys/own");
    assert_eq!(status(&alice, Method::PUT, &path, &v1).await, 400);
    // Version 2 boxes up to 4 KiB (a key sealed to a KEM key is ~1.7 KB).
    let mut big = own_vault_boxes(&alice, &v);
    big.envelopes[0].envelope.resize(4097, 0);
    assert_eq!(status(&alice, Method::PUT, &path, &big).await, 400);
    // An epoch one doesn't hold: refused, and nothing changes (all or none).
    let mut more = own_vault_boxes(&alice, &v);
    more.envelopes.push(OwnKeyEnvelope {
        epoch: 3,
        envelope: more.envelopes[0].envelope.clone(),
    });
    assert_eq!(status(&alice, Method::PUT, &path, &more).await, 409);
    let r: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    assert!(
        r.envelopes
            .iter()
            .all(|e| e.envelope[0] == crypto::HPKE_VERSION)
    );

    let export: EncryptedExport = alice.api.get("/me/export").await;
    assert_eq!(export.format, EXPORT_FORMAT);
    let _: () = alice.api.put(&path, &own_vault_boxes(&alice, &v)).await;
    // An export holding them says so: an older `notekpr recover` can't
    // open them.
    let export: EncryptedExport = alice.api.get("/me/export").await;
    assert_eq!(export.format, EXPORT_FORMAT_KEM);
    let r: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    assert_eq!(r.envelopes.len(), 2);
    assert!(
        r.envelopes
            .iter()
            .all(|e| e.envelope[0] == HPKE_VERSION_KEM)
    );
    engine::keyring_from_response(&alice.account, &alice.id, &v, &r).unwrap();
    // Bob's are his own, untouched.
    let bobs: VaultKeysResponse = bob.api.get(&format!("/vaults/{v}/keys")).await;
    assert_eq!(
        bobs.envelopes
            .iter()
            .map(|e| &e.envelope)
            .collect::<Vec<_>>(),
        bobs_before
            .envelopes
            .iter()
            .map(|e| &e.envelope)
            .collect::<Vec<_>>()
    );
    // Someone else's vault: 404.
    let carol = new_user(&srv.base, "carol").await;
    assert_eq!(
        status(&carol, Method::PUT, &path, &own_vault_boxes(&alice, &v)).await,
        404
    );
}

#[tokio::test]
async fn a_note_s_recipient_replaces_their_boxes_and_keeps_the_grant() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Family").await;
    let o = random_id();
    let ring = share_note(&alice, &v, &o, &bob).await;
    let (epoch, key) = ring.current().unwrap();
    let _: () = alice
        .api
        .put(
            &format!("/vaults/{v}/objects/{o}/keys/signatures"),
            &SignGrantsRequest {
                grants: vec![GrantSignature {
                    user_id: bob.id.clone(),
                    epoch,
                    signature: memberlog::sign_note_grant(
                        &alice.account,
                        &v,
                        &o,
                        &bob.id,
                        epoch,
                        key,
                    ),
                    pq_signature: None,
                }],
            },
        )
        .await;
    let before: ObjectKeysResponse = bob.api.get(&format!("/vaults/{v}/objects/{o}/keys")).await;
    let grant = before.envelopes[0].signature.clone();
    assert!(grant.is_some());

    let kem = bob.account.pq_public().kem_public;
    let scope = keys::object_scope(&v, &o);
    let boxes = OwnKeysRequest {
        envelopes: vec![OwnKeyEnvelope {
            epoch,
            envelope: keys::wrap_vault_key(key, &scope, epoch, &bob.id, Recipient::Kem(&kem))
                .unwrap(),
        }],
    };
    let path = format!("/vaults/{v}/objects/{o}/keys/own");
    // A vault member has no box of their own here: 404, as for strangers.
    assert_eq!(status(&alice, Method::PUT, &path, &boxes).await, 404);
    let carol = new_user(&srv.base, "carol").await;
    assert_eq!(status(&carol, Method::PUT, &path, &boxes).await, 404);
    // An epoch bob doesn't hold.
    let mut wrong = boxes.clone();
    wrong.envelopes[0].epoch = epoch + 1;
    assert_eq!(status(&bob, Method::PUT, &path, &wrong).await, 409);

    let _: () = bob.api.put(&path, &boxes).await;
    let after: ObjectKeysResponse = bob.api.get(&format!("/vaults/{v}/objects/{o}/keys")).await;
    assert_eq!(after.envelopes.len(), 1);
    assert_eq!(after.envelopes[0].envelope[0], HPKE_VERSION_KEM);
    assert_eq!(after.envelopes[0].signature, grant, "the grant stays");
    assert_eq!(after.envelopes[0].signed_by, before.envelopes[0].signed_by);
    // And it still checks out against the owner's grant.
    let got = engine::object_keyring_for_recipient(
        &bob.account,
        &bob.id,
        &v,
        &after,
        Some((&alice.account.public(), None)),
    )
    .unwrap();
    assert_eq!(got.get(epoch).unwrap().0, key.0);
}

#[tokio::test]
async fn a_device_upgrades_itself_once() {
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
    let kem = DeviceKem::generate();
    let upgrade = |kem: &DeviceKem| DeviceKemRequest {
        kem_public: kem.public.clone(),
        approval_signature: alice
            .account
            .sign_device_approval_v2(
                &alice.id,
                &alice.device_id,
                &alice.device.public,
                &kem.public,
            )
            .to_vec(),
        account_envelope: keys::wrap_account_for_device(
            &alice.account,
            Recipient::Kem(&kem.public),
            &alice.id,
            &alice.device_id,
        )
        .unwrap(),
        pq_signature: None,
    };
    let path = format!("/devices/{}/kem", alice.device_id);

    // Not from another session than the device's own.
    let (other, _) = dev_login(&srv.base, "alice").await;
    assert_eq!(
        other.status(Method::PUT, &path, Some(&upgrade(&kem))).await,
        404
    );
    // An envelope sealed with X25519 alone isn't an upgrade.
    let mut v1 = upgrade(&kem);
    v1.account_envelope = keys::wrap_account_for_device(
        &alice.account,
        Recipient::X25519(&alice.device.public),
        &alice.id,
        &alice.device_id,
    )
    .unwrap();
    assert_eq!(status(&alice, Method::PUT, &path, &v1).await, 400);
    // An approval for another key.
    let mut bad = upgrade(&kem);
    bad.approval_signature = upgrade(&DeviceKem::generate()).approval_signature;
    assert_eq!(status(&alice, Method::PUT, &path, &bad).await, 403);

    let _: () = alice.api.put(&path, &upgrade(&kem)).await;
    let env: DeviceEnvelope = alice
        .api
        .get(&format!("/devices/{}/envelope", alice.device_id))
        .await;
    assert_eq!(env.account_envelope[0], HPKE_VERSION_KEM);
    let device = DeviceKey::from_secrets(alice.device.secret, Some(kem.seed)).unwrap();
    let secret = device
        .unwrap_account(&env.account_envelope, &alice.id, &alice.device_id)
        .unwrap();
    assert_eq!(secret.public(), alice.account.public());
    let devices: Vec<DeviceInfo> = alice.api.get("/devices").await;
    assert_eq!(
        devices[0].kem_public.as_deref(),
        Some(kem.public.as_slice())
    );

    // A retry (the same key) is taken; another key isn't.
    let _: () = alice.api.put(&path, &upgrade(&kem)).await;
    assert_eq!(
        status(&alice, Method::PUT, &path, &upgrade(&DeviceKem::generate())).await,
        409
    );
}

#[tokio::test]
async fn administrators_see_who_has_upgraded() {
    let srv = start().await;
    // The first account is an administrator.
    let alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    // A vault from before: its key is sealed to bob with X25519 alone.
    let v = bob.create_vault("Family").await;
    let of = |users: &[AdminUser], id: &str| {
        let u = users.iter().find(|u| u.id == id).unwrap();
        (u.pq_keys, u.devices_not_upgraded, u.boxes_not_upgraded)
    };
    let totals = |s: &AdminStats| {
        (
            s.accounts_not_upgraded,
            s.devices_not_upgraded,
            s.boxes_not_upgraded,
        )
    };
    let users: Vec<AdminUser> = alice.api.get("/admin/users").await;
    assert_eq!(of(&users, &alice.id), (false, 1, 0));
    assert_eq!(of(&users, &bob.id), (false, 1, 1));
    let stats: AdminStats = alice.api.get("/admin/stats").await;
    assert_eq!(totals(&stats), (2, 2, 1));

    publish(&bob).await;
    let kem = DeviceKem::generate();
    let _: () = bob
        .api
        .put(
            &format!("/devices/{}/kem", bob.device_id),
            &DeviceKemRequest {
                kem_public: kem.public.clone(),
                approval_signature: bob
                    .account
                    .sign_device_approval_v2(
                        &bob.id,
                        &bob.device_id,
                        &bob.device.public,
                        &kem.public,
                    )
                    .to_vec(),
                account_envelope: keys::wrap_account_for_device(
                    &bob.account,
                    Recipient::Kem(&kem.public),
                    &bob.id,
                    &bob.device_id,
                )
                .unwrap(),
                pq_signature: None,
            },
        )
        .await;
    // Not upgraded while a key is still sealed to him with X25519 alone.
    let users: Vec<AdminUser> = alice.api.get("/admin/users").await;
    assert_eq!(of(&users, &bob.id), (true, 0, 1));
    let _: () = bob
        .api
        .put(&format!("/vaults/{v}/keys/own"), &own_vault_boxes(&bob, &v))
        .await;
    let users: Vec<AdminUser> = alice.api.get("/admin/users").await;
    assert_eq!(of(&users, &bob.id), (true, 0, 0));
    assert_eq!(of(&users, &alice.id), (false, 1, 0));
    let stats: AdminStats = alice.api.get("/admin/stats").await;
    assert_eq!(totals(&stats), (1, 1, 0));
}

#[tokio::test]
async fn a_new_device_with_a_kem_key_is_approved_with_it() {
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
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
    // The approving device sees the KEM key, and both show code v3.
    let devices: Vec<DeviceInfo> = alice.api.get("/devices").await;
    let pending = devices.iter().find(|d| d.id == dev2_id).unwrap();
    assert_eq!(pending.kem_public.as_deref(), Some(kem2.as_slice()));
    let code = |kem: Option<&[u8]>| {
        keys::device_verification_code(
            &alice.id,
            &dev2_id,
            &dev2.public,
            kem,
            &alice.account.public(),
        )
    };
    assert_ne!(code(Some(&kem2)), code(None));

    let activate = |sig: Vec<u8>, envelope: Vec<u8>| ActivateDeviceRequest {
        account_envelope: envelope,
        signature: sig,
        pq_signature: None,
    };
    let v2_box =
        keys::wrap_account_for_device(&alice.account, dev2.recipient(), &alice.id, &dev2_id)
            .unwrap();
    let v1_box = keys::wrap_account_for_device(
        &alice.account,
        Recipient::X25519(&dev2.public),
        &alice.id,
        &dev2_id,
    )
    .unwrap();
    let v1_sig = alice
        .account
        .sign_device_approval(&alice.id, &dev2_id, &dev2.public)
        .to_vec();
    let v2_sig = alice
        .account
        .sign_device_approval_v2(&alice.id, &dev2_id, &dev2.public, &kem2)
        .to_vec();
    let path = format!("/devices/{dev2_id}/activate");
    // An approval that doesn't cover its KEM key (an older app, or a server
    // that hid the key from it), or a box sealed with X25519 alone: refused.
    assert_eq!(
        alice
            .api
            .status(Method::POST, &path, Some(&activate(v1_sig, v2_box.clone())))
            .await,
        403
    );
    assert_eq!(
        alice
            .api
            .status(Method::POST, &path, Some(&activate(v2_sig.clone(), v1_box)))
            .await,
        400
    );
    let _: () = alice.api.post(&path, &activate(v2_sig, v2_box)).await;
    let env: DeviceEnvelope = api2.get(&format!("/devices/{dev2_id}/envelope")).await;
    assert_eq!(
        dev2.unwrap_account(&env.account_envelope, &alice.id, &dev2_id)
            .unwrap()
            .public(),
        alice.account.public()
    );
}

#[tokio::test]
async fn a_new_account_starts_with_its_keys() {
    let srv = start().await;
    let (api, s) = dev_login(&srv.base, "erin").await;
    let uid = s.user.id.clone();
    let account = AccountSecret::generate();
    let device = DeviceKey::generate();
    let device_id = random_id();
    let kem = device.kem_public().unwrap().to_vec();
    let req = AccountSetupRequest {
        key: PublicAccountKey::new(
            &uid,
            1,
            &account.public(),
            &account.sign_account_key(&uid, 1),
        ),
        recovery_envelope: Some(keys::RecoveryKey::generate().wrap_account(&account, &uid)),
        device: Some(FirstDevice {
            registration: DeviceRegistration {
                device_id: device_id.clone(),
                name: "browser".into(),
                enc_public: device.public.to_vec(),
                kem_public: Some(kem.clone()),
            },
            account_envelope: keys::wrap_account_for_device(
                &account,
                device.recipient(),
                &uid,
                &device_id,
            )
            .unwrap(),
            approval_signature: account
                .sign_device_approval_v2(&uid, &device_id, &device.public, &kem)
                .to_vec(),
            pq_signature: None,
        }),
        pq_keys: Some(AccountPqKeys::new(&uid, account.sign_pq_keys(&uid))),
    };
    // An account secret's box over 4 KiB isn't one.
    let mut big = req.clone();
    big.device
        .as_mut()
        .unwrap()
        .account_envelope
        .resize(4097, 0);
    assert_eq!(
        api.status(Method::PUT, "/me/account-key", Some(&big)).await,
        400
    );
    let _: () = api.put("/me/account-key", &req).await;
    let got: AccountPqKeys = api.get(&format!("/users/{uid}/pq-keys")).await;
    assert_eq!(got.verify(&account.public()).unwrap(), account.pq_public());
    let devices: Vec<DeviceInfo> = api.get("/devices").await;
    assert_eq!(devices[0].kem_public.as_deref(), Some(kem.as_slice()));
}

/// A rotation carries a box for every member and everyone a note is
/// shared with, ~1.7 KB each sealed to KEM keys: more than the 1 MiB other
/// requests may be.
#[tokio::test]
async fn rotations_may_be_larger_than_other_requests() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Family").await;
    let large = serde_json::json!({ "padding": "x".repeat(3 * 1024 * 1024) });
    let rotate = alice
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/keys/rotate"),
            Some(&large),
        )
        .await;
    assert_ne!(rotate, 413, "turned away for its size");
    let other = alice
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/keys/grant"),
            Some(&large),
        )
        .await;
    assert_eq!(other, 413);
}

#[tokio::test]
async fn the_new_routes_wait_while_the_server_is_read_only() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Family").await;
    srv.set(InstanceSettingsUpdate {
        read_only: Some(true),
        ..Default::default()
    })
    .await;
    assert_eq!(
        status(&alice, Method::PUT, "/me/pq-keys", &pq_keys(&alice)).await,
        503
    );
    let path = format!("/vaults/{v}/keys/own");
    assert_eq!(
        status(&alice, Method::PUT, &path, &own_vault_boxes(&alice, &v)).await,
        503
    );
    // Reading still works.
    let _: Vec<AccountPqKeys> = alice.api.get(&format!("/vaults/{v}/pq-keys")).await;
}

/// Checkpoint the write-ahead log now (`db::checkpoint`), trying again
/// while the server's own checkpoint is under way.
async fn checkpointed(srv: &TestServer) {
    for _ in 0..100 {
        if notekpr_server::db::checkpoint(&srv.state.db).await.unwrap() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the write-ahead log was never checkpointed");
}

/// Wait (at most 20 s) until the server's own checkpoints made `what` leave
/// the database's files.
async fn gone_by_itself(srv: &TestServer, what: &[u8]) {
    for _ in 0..200 {
        if !holds(&database_files(srv), what) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("still in the database's files");
}

/// Everything in the database's files: the database and its write-ahead
/// log.
fn database_files(srv: &TestServer) -> Vec<u8> {
    let path = srv.state.config.db_path();
    let mut all = std::fs::read(&path).unwrap();
    if let Ok(wal) = std::fs::read(format!("{}-wal", path.display())) {
        all.extend(wal);
    }
    all
}

/// Whether any of `what` (random bytes) is still there: any 16 bytes of it,
/// since what's left of a cell may be partly overwritten by another.
fn holds(files: &[u8], what: &[u8]) -> bool {
    what.windows(16)
        .any(|part| files.windows(16).any(|w| w == part))
}

/// A box replaced is gone from the database's files, not only from its
/// tables, once the write-ahead log is checkpointed.
#[tokio::test]
async fn replaced_boxes_are_gone_from_the_files() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Family").await;
    let r: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    let old = r.envelopes[0].envelope.clone();
    checkpointed(&srv).await;
    assert!(
        holds(&database_files(&srv), &old),
        "the test looks in the right place"
    );

    let _: () = alice
        .api
        .put(
            &format!("/vaults/{v}/keys/own"),
            &own_vault_boxes(&alice, &v),
        )
        .await;
    checkpointed(&srv).await;
    assert!(!holds(&database_files(&srv), &old));
}

/// What's deleted is overwritten in its page (`secure_delete`), not left
/// in free space: the boxes of the vault's key of a member who left.
#[tokio::test]
async fn deleted_boxes_are_overwritten() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    let r: VaultKeysResponse = bob.api.get(&format!("/vaults/{v}/keys")).await;
    let bobs = r.envelopes[0].envelope.clone();
    checkpointed(&srv).await;
    assert!(
        holds(&database_files(&srv), &bobs),
        "the test looks in the right place"
    );

    // Bob leaves: his boxes are deleted, and nothing takes their place.
    assert_eq!(
        bob.api
            .status::<()>(
                Method::DELETE,
                &format!("/vaults/{v}/members/{}", bob.id),
                None
            )
            .await,
        204
    );
    checkpointed(&srv).await;
    assert!(!holds(&database_files(&srv), &bobs));
}

/// The server checkpoints by itself after keys are sealed again: nothing
/// asks it to here.
#[tokio::test]
async fn replaced_boxes_leave_the_files_by_themselves() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Family").await;
    let r: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    let old = r.envelopes[0].envelope.clone();
    let _: () = alice
        .api
        .put(
            &format!("/vaults/{v}/keys/own"),
            &own_vault_boxes(&alice, &v),
        )
        .await;
    gone_by_itself(&srv, &old).await;
}

/// A reader on an older snapshot holds the checkpoint back, never the
/// writes: the checkpoint waits for no one, and tries again once it's gone.
#[tokio::test]
async fn a_long_reader_holds_up_no_writes() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Family").await;
    let r: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    let old = r.envelopes[0].envelope.clone();
    let mut reader = srv.state.db.begin().await.unwrap();
    let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vault_keys")
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let _: () = alice
        .api
        .put(
            &format!("/vaults/{v}/keys/own"),
            &own_vault_boxes(&alice, &v),
        )
        .await;
    // The checkpoint starts a second later; writes go on meanwhile.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    for _ in 0..5 {
        let started = std::time::Instant::now();
        let _: PrefsBlob = alice
            .api
            .put(
                "/me/prefs",
                &PutPrefsRequest {
                    ciphertext: alice.account.seal_private(&alice.id, b"{}"),
                    expected_version: alice.api.get::<PrefsBlob>("/me/prefs").await.version,
                },
            )
            .await;
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    reader.rollback().await.unwrap();
    gone_by_itself(&srv, &old).await;
}
