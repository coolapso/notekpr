//! Post-quantum keys in the CLI (#77, #78; docs/protocol.md §4.1): an
//! account and device from before upgrade themselves, a retry sends the key
//! already saved, keys are sealed to people's KEM keys, and someone pinned
//! with keys is never sealed to with X25519 alone.

use std::sync::Arc;

use notekpr_cli::account::{self, Adopt};
use notekpr_cli::api::{Api, Credentials};
use notekpr_cli::profile::ProfileStore;
use notekpr_cli::secrets::SecretStore;
use notekpr_cli::session::Session;
use notekpr_core::crypto::{HPKE_VERSION, HPKE_VERSION_KEM, hpke_version};
use notekpr_core::engine::{self, KemKeys, VaultMeta};
use notekpr_core::keys::{AccountSecret, DeviceKem};
use notekpr_core::protocol::*;
use zeroize::Zeroizing;

use crate::common::*;

/// An account as apps before #77 made it: X25519 boxes only, a device
/// without a KEM key, a vault; handed to a profile of the CLI.
struct Old {
    session: Arc<Session>,
    account: AccountSecret,
    vault: String,
}

async fn old_account(srv: &TestServer, name: &str) -> Old {
    let s = Api::new(&srv.url, Credentials::None)
        .unwrap()
        .dev_login(name)
        .await
        .unwrap();
    let uid = s.user.id.clone();
    let api = Api::new(&srv.url, Credentials::Session(s.token.clone())).unwrap();
    let b = engine::bootstrap_account(&uid, "old browser", false).unwrap();
    assert!(b.device.kem.is_none());
    api.put::<_, ()>("/me/account-key", &b.request)
        .await
        .unwrap();
    let (req, _) = engine::new_vault(
        &b.account,
        &uid,
        &VaultMeta::named("Old"),
        notekpr_core::now_ms(),
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let _: VaultInfo = api.post("/vaults", &req).await.unwrap();
    let dirs = srv.dirs(name);
    account::adopt(
        &dirs,
        name,
        Adopt {
            server: srv.url.clone(),
            user_id: uid.clone(),
            display_name: name.into(),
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
    Old {
        session: Arc::new(Session::open(&dirs, name).unwrap()),
        account: b.account.clone(),
        vault: req.id,
    }
}

fn versions(r: &VaultKeysResponse, user: &str) -> Vec<u8> {
    r.envelopes
        .iter()
        .filter(|e| e.user_id == user)
        .map(|e| hpke_version(&e.envelope).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_from_before_upgrades_once() {
    let srv = start().await;
    let old = old_account(&srv, "erin").await;
    let s = &old.session;
    let uid = s.user_id.clone();
    let device_id = s.profile.device_id.clone().unwrap();
    let before: VaultKeysResponse = s.api.vault_keys(&old.vault).await.unwrap();
    assert_eq!(versions(&before, &uid), vec![HPKE_VERSION]);

    // Opening it (a command, the sync daemon) upgrades it.
    let _hub = hub(s).await;

    // The account's keys, as derived from its secret.
    let shown: AccountPqKeys = s.api.get(&format!("/users/{uid}/pq-keys")).await.unwrap();
    assert_eq!(
        shown.verify(&old.account.public()).unwrap(),
        old.account.pq_public()
    );
    // This device's KEM key: saved here, known to the server, and the
    // account secret sealed to it.
    let device = SecretStore::open(&s.data_dir())
        .unwrap()
        .load_device(&uid, &device_id)
        .unwrap()
        .unwrap();
    let kem = device.kem_public().expect("saved").to_vec();
    let devices: Vec<DeviceInfo> = s.api.get("/devices").await.unwrap();
    assert_eq!(devices[0].kem_public.as_deref(), Some(kem.as_slice()));
    let env: DeviceEnvelope = s
        .api
        .get(&format!("/devices/{device_id}/envelope"))
        .await
        .unwrap();
    assert_eq!(hpke_version(&env.account_envelope), Ok(HPKE_VERSION_KEM));
    assert_eq!(
        device
            .unwrap_account(&env.account_envelope, &uid, &device_id)
            .unwrap()
            .public(),
        old.account.public()
    );
    // Its approval with both halves (#79), the account's keys published by
    // then: as the server noted.
    let audit: Vec<AuditEntry> = s.api.get("/me/audit").await.unwrap();
    let upgrade = audit.iter().find(|e| e.action == "device.upgrade").unwrap();
    assert_eq!(upgrade.details["hybrid"], true);
    // Its own boxes of the vault, sealed again.
    let after: VaultKeysResponse = s.api.vault_keys(&old.vault).await.unwrap();
    assert_eq!(versions(&after, &uid), vec![HPKE_VERSION_KEM]);
    let export: EncryptedExport = s.api.get("/me/export").await.unwrap();
    // Format 3 once the owner's app wrote her keys into the vault's log too
    // (#79), which it may have by now.
    assert!(
        [EXPORT_FORMAT_KEM, EXPORT_FORMAT_PQ].contains(&export.format),
        "{}",
        export.format
    );

    // Again (the next day): nothing changes, nothing fails.
    ProfileStore::new(&srv.dirs("erin"), "erin")
        .unwrap()
        .update(|p| p.pq_checked_at = 0)
        .unwrap();
    let again = Arc::new(Session::open(&srv.dirs("erin"), "erin").unwrap());
    again.upgrade_pq(true).await.unwrap();
    let devices: Vec<DeviceInfo> = again.api.get("/devices").await.unwrap();
    assert_eq!(devices[0].kem_public.as_deref(), Some(kem.as_slice()));
}

/// The device's key was saved, then the upgrade stopped before the server
/// had it: the next try sends that key, never a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_upgrade_sends_the_key_it_saved() {
    let srv = start().await;
    let old = old_account(&srv, "erin").await;
    let s = &old.session;
    let uid = s.user_id.clone();
    let device_id = s.profile.device_id.clone().unwrap();
    let secrets = SecretStore::open(&s.data_dir()).unwrap();
    let mut device = secrets.load_device(&uid, &device_id).unwrap().unwrap();
    device.kem = Some(DeviceKem::generate());
    secrets.save_device(&uid, &device_id, &device).unwrap();

    s.upgrade_pq(true).await.unwrap();
    let devices: Vec<DeviceInfo> = s.api.get("/devices").await.unwrap();
    assert_eq!(devices[0].kem_public.as_deref(), device.kem_public());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_go_to_kem_keys_and_pinned_ones_hold() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let bob = login(&srv, "bob").await;
    // New accounts start with their keys.
    for s in [&alice, &bob] {
        let _: AccountPqKeys = s
            .api
            .get(&format!("/users/{}/pq-keys", s.user_id))
            .await
            .unwrap();
    }
    let v = notekpr_cli::manage::create_vault(&alice, "Family")
        .await
        .unwrap();
    let vid = v.replica.id.clone();
    let h = hub(&alice).await;
    let vault = h.resolve("Family").await.unwrap();
    share(&alice, &vault, "bob", Role::Editor, false)
        .await
        .unwrap();
    let r: VaultKeysResponse = bob.api.vault_keys(&vid).await.unwrap();
    assert_eq!(versions(&r, &bob.user_id), vec![HPKE_VERSION_KEM]);
    let r: VaultKeysResponse = alice.api.vault_keys(&vid).await.unwrap();
    assert_eq!(versions(&r, &alice.user_id), vec![HPKE_VERSION_KEM]);

    // A rotation seals the new key to bob's KEM key too.
    let epoch = alice.rotate_keys(&vault).await.unwrap();
    let r: VaultKeysResponse = bob.api.vault_keys(&vid).await.unwrap();
    assert_eq!(
        versions(&r, &bob.user_id),
        vec![HPKE_VERSION_KEM, HPKE_VERSION_KEM]
    );

    // The server hides bob's keys: alice's app leaves him out of the next
    // key rather than sealing it to him with X25519.
    sqlx::query("UPDATE account_keys SET kem_public = NULL WHERE user_id = ?")
        .bind(&bob.user_id)
        .execute(&srv.state.db)
        .await
        .unwrap();
    let next = alice.rotate_keys(&vault).await.unwrap();
    assert_eq!(next, epoch + 1);
    let r: VaultKeysResponse = bob.api.vault_keys(&vid).await.unwrap();
    assert!(r.envelopes.iter().all(|e| e.epoch < next), "no key for bob");
    let members: Vec<MemberInfo> = alice.api.members(&vid).await.unwrap();
    let b = members.iter().find(|m| m.user.id == bob.user_id).unwrap();
    assert!(!b.has_current_key);
}

/// The desktop app's Markdown folder shares the window's device: the
/// window upgrades it and hands the key over; the folder never makes one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_leaves_the_windows_device_alone() {
    use notekpr_cli::hub::{Hub, HubOptions};
    let srv = start().await;
    let old = old_account(&srv, "erin").await;
    let s = &old.session;
    let uid = s.user_id.clone();
    let device_id = s.profile.device_id.clone().unwrap();
    let _hub = Hub::start(
        s.clone(),
        HubOptions {
            catch_up: true,
            offline_ok: true,
            shared_device: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let devices: Vec<DeviceInfo> = s.api.get("/devices").await.unwrap();
    assert!(devices[0].kem_public.is_none(), "the window's to do");
    let kept = SecretStore::open(&s.data_dir())
        .unwrap()
        .load_device(&uid, &device_id)
        .unwrap()
        .unwrap();
    assert!(kept.kem.is_none());
    // The account's keys are the account's: published.
    let _: AccountPqKeys = s.api.get(&format!("/users/{uid}/pq-keys")).await.unwrap();
}

/// What's pinned stays with the person's other apps (synced settings);
/// and the daily check pins keys only for people this app itself checked
/// the account key of.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pins_are_shared_and_made_only_against_checked_keys() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let bob = login(&srv, "bob").await;
    let carol = login(&srv, "carol").await;
    let v = notekpr_cli::manage::create_vault(&alice, "Family")
        .await
        .unwrap();
    let h = hub(&alice).await;
    let vault = h.resolve("Family").await.unwrap();
    let _ = v;
    share(&alice, &vault, "bob", Role::Editor, false)
        .await
        .unwrap();
    // Bob's keys, pinned on sharing, are in alice's synced settings too.
    let (prefs, _) = notekpr_cli::prefs::read(&alice).await.unwrap();
    let synced = prefs["pq_pins"].as_object().unwrap();
    assert!(synced.contains_key(&bob.user_id));
    assert_eq!(prefs["kem_seen"], serde_json::Value::Bool(true));

    // Carol's account key is pinned only by alice's other apps (synced):
    // this app didn't check it, so the daily check doesn't vouch for her
    // post-quantum keys with it — though alice can look her up.
    srv.set(InstanceSettingsUpdate {
        user_directory: Some(UserDirectory::Search),
        ..Default::default()
    })
    .await;
    let _: PublicUser = alice
        .api
        .get(&format!("/users/{}", carol.user_id))
        .await
        .unwrap();
    let dirs = srv.dirs("alice");
    let store = ProfileStore::new(&dirs, "alice").unwrap();
    store
        .update(|p| {
            p.synced_trust
                .pins
                .insert(carol.user_id.clone(), "ANY".into());
            p.pq_checked_at = 0;
        })
        .unwrap();
    let again = Arc::new(Session::open(&dirs, "alice").unwrap());
    again.upgrade_pq(true).await.unwrap();
    let p = store.load().unwrap().unwrap();
    assert!(!p.pq_pins.contains_key(&carol.user_id));
    assert!(p.pq_pins.contains_key(&bob.user_id));
}

/// Once the account's apps use post-quantum keys, a new device set up
/// without a KEM key (an older app, or a server hiding that it takes them)
/// isn't approved: its code isn't even shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_without_a_kem_key_isnt_approved_once_they_are_used() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let s = Api::new(&srv.url, Credentials::None)
        .unwrap()
        .dev_login("alice")
        .await
        .unwrap();
    let other = Api::new(&srv.url, Credentials::Session(s.token)).unwrap();
    let (_, reg) = engine::new_device("older app", false);
    other.post::<_, ()>("/devices", &reg).await.unwrap();
    let e = notekpr_cli::manage::pending_device(&alice, &reg.device_id)
        .await
        .unwrap_err();
    assert!(
        format!("{e:#}").contains("without post-quantum keys"),
        "{e:#}"
    );
    let devices: Vec<DeviceInfo> = alice.api.get("/devices").await.unwrap();
    let pending = devices.iter().find(|d| d.id == reg.device_id).unwrap();
    assert!(
        notekpr_cli::manage::approve_device(&alice, pending)
            .await
            .is_err()
    );
    let devices: Vec<DeviceInfo> = alice.api.get("/devices").await.unwrap();
    let still = devices.iter().find(|d| d.id == reg.device_id).unwrap();
    assert_eq!(still.status, DeviceStatus::Pending);
}

/// An agent's setup that stopped after saving its key uploads it again,
/// with its post-quantum keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retried_agent_setup_keeps_its_post_quantum_keys() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let created = notekpr_cli::manage::create_agent(&alice, "Assistant")
        .await
        .unwrap();
    let secret_file = srv.path("assistant.secret");
    notekpr_cli::fsutil::create_private_file(
        &secret_file,
        created.credential.client_secret.as_bytes(),
    )
    .unwrap();
    let dirs = srv.dirs("agent-host");
    let ps = ProfileStore::new(&dirs, "assistant").unwrap();
    // Saved, never uploaded.
    let account = AccountSecret::generate();
    SecretStore::open(&ps.data_dir())
        .unwrap()
        .save_account(&created.agent.id, &account)
        .unwrap();
    let setup = account::agent_setup(
        &dirs,
        "assistant",
        account::AgentSetupOptions {
            server: srv.url.clone(),
            insecure_http: false,
            client_id: created.credential.client_id.clone(),
            client_secret_file: secret_file,
        },
    )
    .await
    .unwrap();
    assert_eq!(setup.fingerprint, account.public().fingerprint());
    let keys: AccountPqKeys = alice
        .api
        .get(&format!("/users/{}/pq-keys", setup.agent_id))
        .await
        .unwrap();
    assert_eq!(keys.verify(&account.public()).unwrap(), account.pq_public());
    assert!(ps.load().unwrap().unwrap().kem_seen);
}

/// An upgrade the server refused (read-only, say) is tried again by the
/// sync daemon: when the server accepts changes again, and when it
/// connects (the server may have been updated meanwhile).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_upgrade_is_tried_again() {
    use notekpr_core::protocol::InstanceSettingsUpdate;
    let srv = start().await;
    let erin = old_account(&srv, "erin").await;
    let finn = old_account(&srv, "finn").await;
    let set_read_only = |on: bool| {
        let state = srv.state.clone();
        async move {
            let change = InstanceSettingsUpdate {
                read_only: Some(on),
                ..Default::default()
            };
            state.instance.update(&state.db, &change).await.unwrap();
        }
    };
    let upgraded = |s: Arc<Session>| async move {
        s.api
            .get::<AccountPqKeys>(&format!("/users/{}/pq-keys", s.user_id))
            .await
            .is_ok()
    };

    set_read_only(true).await;
    let erin_live = live(hub(&erin.session).await).await;
    let finn_hub = hub(&finn.session).await;
    assert!(!upgraded(erin.session.clone()).await, "refused");
    assert!(!upgraded(finn.session.clone()).await, "refused");

    set_read_only(false).await;
    eventually(10, "erin's daemon upgrades once it may", || {
        upgraded(erin.session.clone())
    })
    .await;
    let uid = erin.session.user_id.clone();
    eventually(10, "and seals its own boxes again", || async {
        let r: VaultKeysResponse = erin.session.api.vault_keys(&erin.vault).await.unwrap();
        versions(&r, &uid) == vec![HPKE_VERSION_KEM]
    })
    .await;
    let finn_live = live(finn_hub).await;
    eventually(10, "finn's daemon upgrades as it connects", || {
        upgraded(finn.session.clone())
    })
    .await;
    erin_live.stop().await;
    finn_live.stop().await;
}

/// A copy kept of a vault one was removed from has nothing to seal again:
/// it doesn't hold the daily check up (which would otherwise run on every
/// connect).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vault_left_doesnt_hold_the_upgrade_up() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    let bob = login(&srv, "bob").await;
    notekpr_cli::manage::create_vault(&alice, "Team")
        .await
        .unwrap();
    let alice_hub = hub(&alice).await;
    let v = alice_hub.resolve("Team").await.unwrap();
    let vid = v.lock().await.id().to_string();
    share(&alice, &v, "bob", Role::Viewer, false).await.unwrap();
    drop(hub(&bob).await);
    assert!(bob.local_vault_ids().contains(&vid), "a copy kept");
    notekpr_cli::manage::unshare(&alice, &v, "bob")
        .await
        .unwrap();

    let ps = ProfileStore::new(&srv.dirs("bob"), "bob").unwrap();
    ps.update(|p| p.pq_checked_at = 0).unwrap();
    let again = Arc::new(Session::open(&srv.dirs("bob"), "bob").unwrap());
    again.upgrade_pq(true).await.unwrap();
    assert!(
        ps.load().unwrap().unwrap().pq_checked_at > 0,
        "checked through"
    );
}
