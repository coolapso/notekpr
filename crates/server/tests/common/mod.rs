#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use notekpr_core::doc::{IndexDoc, NoteDoc};
use notekpr_core::keys::{self, AccountSecret, DeviceKey, RecoveryKey, VaultKey, VaultKeyring};
use notekpr_core::protocol::*;
use notekpr_core::{crypto::Purpose, random_id};
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_tungstenite::tungstenite::Message;

pub struct TestServer {
    pub base: String,
    pub ws: String,
    /// Shared by the next version of a server ([`start_next`]).
    pub dir: std::sync::Arc<tempfile::TempDir>,
    pub state: notekpr_server::state::AppState,
}

impl TestServer {
    /// Change instance settings, as an administrator does while it runs.
    pub async fn set(&self, change: InstanceSettingsUpdate) {
        self.state
            .instance
            .update(&self.state.db, &change)
            .await
            .unwrap();
    }
}

/// Delete from the file store what is due at `now`, as the server does
/// every few minutes.
pub async fn delete_due(state: &notekpr_server::state::AppState, now: i64) -> u64 {
    let keep = state.instance.settings().keep_deleted_files_ms();
    state.blobs.delete_due(now, keep).await.unwrap()
}

pub async fn start() -> TestServer {
    start_with(|_| {}).await
}

pub async fn start_with(f: impl FnOnce(&mut notekpr_server::config::Config)) -> TestServer {
    serve_in(std::sync::Arc::new(tempfile::tempdir().unwrap()), f).await
}

/// The next version of a server, started beside it on the same database
/// (an update): it takes over writing when that one hands over.
pub async fn start_next(srv: &TestServer) -> TestServer {
    serve_in(srv.dir.clone(), |_| {}).await
}

async fn serve_in(
    dir: std::sync::Arc<tempfile::TempDir>,
    f: impl FnOnce(&mut notekpr_server::config::Config),
) -> TestServer {
    let mut cfg = notekpr_server::config::Config::for_tests(dir.path().to_path_buf());
    f(&mut cfg);
    let (app, state) = notekpr_server::build_for_tests(cfg).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    TestServer {
        base: format!("http://{addr}/api/v1"),
        ws: format!("ws://{addr}/api/v1/ws"),
        dir,
        state,
    }
}

#[derive(Clone)]
pub struct Api {
    pub base: String,
    pub token: Option<String>,
    pub http: reqwest::Client,
}

impl Api {
    pub fn new(base: &str) -> Self {
        Api {
            base: base.to_string(),
            token: None,
            http: reqwest::Client::new(),
        }
    }

    pub fn req(&self, m: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let r = self.http.request(m, format!("{}{}", self.base, path));
        match &self.token {
            Some(t) => r.bearer_auth(t),
            None => r,
        }
    }

    pub async fn status<B: Serialize>(
        &self,
        m: reqwest::Method,
        path: &str,
        body: Option<&B>,
    ) -> u16 {
        let mut r = self.req(m, path);
        if let Some(b) = body {
            r = r.json(b);
        }
        r.send().await.unwrap().status().as_u16()
    }

    /// The status of `GET path`.
    pub async fn get_status(&self, path: &str) -> u16 {
        self.status::<()>(Method::GET, path, None).await
    }

    /// The status of `DELETE path`.
    pub async fn delete_status(&self, path: &str) -> u16 {
        self.status::<()>(Method::DELETE, path, None).await
    }

    /// The status of `POST path`, without a body.
    pub async fn post_status(&self, path: &str) -> u16 {
        self.status::<()>(Method::POST, path, None).await
    }

    pub async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        m: reqwest::Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T, (u16, String)> {
        let mut r = self.req(m, path);
        if let Some(b) = body {
            r = r.json(b);
        }
        let resp = r.send().await.unwrap();
        let st = resp.status().as_u16();
        let text = resp.text().await.unwrap();
        if !(200..300).contains(&st) {
            return Err((st, text));
        }
        let text = if text.is_empty() {
            "null".to_string()
        } else {
            text
        };
        Ok(serde_json::from_str(&text).unwrap_or_else(|e| panic!("decode {path}: {e}: {text}")))
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> T {
        self.call::<(), T>(reqwest::Method::GET, path, None)
            .await
            .unwrap_or_else(|e| panic!("GET {path}: {e:?}"))
    }

    pub async fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, b: &B) -> T {
        self.call(reqwest::Method::POST, path, Some(b))
            .await
            .unwrap_or_else(|e| panic!("POST {path}: {e:?}"))
    }

    pub async fn put<B: Serialize, T: DeserializeOwned>(&self, path: &str, b: &B) -> T {
        self.call(reqwest::Method::PUT, path, Some(b))
            .await
            .unwrap_or_else(|e| panic!("PUT {path}: {e:?}"))
    }

    pub fn raw(&self) -> reqwest::Client {
        self.http.clone()
    }
}

/// A user with one enrolled device, as the web client would set it up.
pub struct User {
    pub api: Api,
    pub id: String,
    pub name: String,
    pub account: AccountSecret,
    pub device: DeviceKey,
    pub device_id: String,
    pub recovery: RecoveryKey,
    pub keyrings: BTreeMap<String, VaultKeyring>,
}

pub async fn dev_login(base: &str, name: &str) -> (Api, SessionResponse) {
    let mut api = Api::new(base);
    let s: SessionResponse = api
        .post(
            "/auth/dev-login",
            &DevLoginRequest {
                username: name.into(),
                display_name: None,
            },
        )
        .await;
    api.token = Some(s.token.clone());
    (api, s)
}

/// People made by [`new_user`], by id: what accepts invitations for them
/// (so `User::share` can take just an id, as before invitations).
static PEOPLE: std::sync::Mutex<BTreeMap<String, (Api, AccountSecret, String)>> =
    std::sync::Mutex::new(BTreeMap::new());

fn person(id: &str) -> Option<(Api, AccountSecret, String)> {
    PEOPLE.lock().unwrap().get(id).cloned()
}

/// The terms an invitation is signed with.
pub fn invitation_terms<'a>(
    id: &'a str,
    vault_id: &'a str,
    object_id: Option<&'a str>,
    invited_by: &'a str,
    invitee: notekpr_core::invitation::Invitee<'a>,
    role: &'a Role,
    created_at: i64,
) -> notekpr_core::invitation::Terms<'a> {
    notekpr_core::invitation::Terms {
        id,
        vault_id,
        object_id,
        invited_by,
        invitee,
        role,
        created_at,
        with_comments: false,
    }
}

pub async fn new_user(base: &str, name: &str) -> User {
    let (api, s) = dev_login(base, name).await;
    let account = AccountSecret::generate();
    let device = DeviceKey::generate();
    let device_id = random_id();
    let recovery = RecoveryKey::generate();
    let uid = s.user.id.clone();
    let req = AccountSetupRequest {
        key: PublicAccountKey::new(
            &uid,
            1,
            &account.public(),
            &account.sign_account_key(&uid, 1),
        ),
        pq_keys: None,
        recovery_envelope: Some(recovery.wrap_account(&account, &uid)),
        device: Some(FirstDevice {
            registration: DeviceRegistration {
                device_id: device_id.clone(),
                name: "test browser".into(),
                enc_public: device.public.to_vec(),
                kem_public: None,
            },
            account_envelope: keys::wrap_account_for_device(
                &account,
                notekpr_core::keys::Recipient::X25519(&device.public),
                &uid,
                &device_id,
            )
            .unwrap(),
            approval_signature: account
                .sign_device_approval(&uid, &device_id, &device.public)
                .to_vec(),
            pq_signature: None,
        }),
    };
    let _: () = api.put("/me/account-key", &req).await;
    PEOPLE.lock().unwrap().insert(
        uid.clone(),
        (api.clone(), account.clone(), name.to_string()),
    );
    User {
        api,
        id: uid,
        name: name.into(),
        account,
        device,
        device_id,
        recovery,
        keyrings: BTreeMap::new(),
    }
}

impl User {
    /// Their public profile, as the server would give it (without asking
    /// it: who may look whom up is tested on its own).
    pub fn public(&self) -> PublicUser {
        PublicUser {
            id: self.id.clone(),
            display_name: self.name.clone(),
            email: Some(format!("{}@{DEV_EMAIL_DOMAIN}", self.name)),
            kind: PrincipalKind::Human,
            account_key: Some(PublicAccountKey::new(
                &self.id,
                1,
                &self.account.public(),
                &self.account.sign_account_key(&self.id, 1),
            )),
        }
    }

    pub async fn create_vault(&mut self, name: &str) -> String {
        let id = random_id();
        let key = VaultKey::generate();
        let mut ring = VaultKeyring::new(&id);
        ring.insert(1, key.clone());
        let meta = ring
            .encrypt_meta(serde_json::json!({ "name": name }).to_string().as_bytes())
            .unwrap();
        let env = keys::wrap_vault_key(
            &key,
            &id,
            1,
            &self.id,
            notekpr_core::keys::Recipient::X25519(&self.account.public().enc_public),
        )
        .unwrap();
        let _: VaultInfo = self
            .api
            .post(
                "/vaults",
                &CreateVaultRequest {
                    id: id.clone(),
                    encrypted_meta: meta,
                    key_envelope: KeyEnvelope {
                        user_id: self.id.clone(),
                        epoch: 1,
                        envelope: env,
                        signature: None,
                        signed_by: None,
                        pq_signature: None,
                    },
                    log_entry: None,
                    signed_from_start: None,
                    kind: Default::default(),
                },
            )
            .await;
        self.keyrings.insert(id.clone(), ring);
        id
    }

    /// A vault whose membership log starts with its creation (R3), and no
    /// more (as apps made them before `signed_from_start`): tests sign the
    /// entries that follow themselves.
    pub async fn create_signed_vault(&mut self, name: &str) -> String {
        let meta = notekpr_core::engine::VaultMeta::named(name);
        let (mut req, ring) = notekpr_core::engine::new_vault(
            &self.account,
            &self.id,
            &meta,
            1,
            &notekpr_core::engine::KemKeys::none(),
            false,
        )
        .unwrap();
        req.signed_from_start = None;
        let _: VaultInfo = self.api.post("/vaults", &req).await;
        self.keyrings.insert(req.id.clone(), ring);
        req.id
    }

    /// This person's quick notes (a vault of that kind), as the apps made it
    /// before `signed_from_start` (tests push unsigned content to it).
    pub async fn create_quick_notes(&mut self) -> Result<VaultInfo, (u16, String)> {
        let meta = notekpr_core::engine::VaultMeta::named(notekpr_core::quick::NAME);
        let (mut req, ring) = notekpr_core::engine::new_vault(
            &self.account,
            &self.id,
            &meta,
            1,
            &notekpr_core::engine::KemKeys::none(),
            false,
        )
        .unwrap();
        req.kind = VaultKind::QuickNotes;
        req.signed_from_start = None;
        let info: VaultInfo = self
            .api
            .call(reqwest::Method::POST, "/vaults", Some(&req))
            .await?;
        self.keyrings.insert(req.id.clone(), ring);
        Ok(info)
    }

    /// A new object's own key, as apps register it before its content
    /// (`kind` says what it is): its key ring and the request.
    pub fn new_key(
        &self,
        vault_id: &str,
        object_id: &str,
        kind: ObjectKind,
    ) -> (VaultKeyring, ObjectKeyUpdate) {
        let (ring, mut req) =
            notekpr_core::engine::new_document_key(self.ring(vault_id), object_id, "Sketch")
                .unwrap();
        req.kind = kind;
        (ring, req)
    }

    /// `PUT /vaults/{v}/objects/{o}/key`; the status and body when refused.
    pub async fn put_key(
        &self,
        vault_id: &str,
        object_id: &str,
        req: &ObjectKeyUpdate,
    ) -> Result<(), (u16, String)> {
        self.api
            .call::<_, ()>(
                reqwest::Method::PUT,
                &format!("/vaults/{vault_id}/objects/{object_id}/key"),
                Some(req),
            )
            .await
    }

    /// A drawing of its own, as apps make one: its key first, then its
    /// first content. Returns its key ring.
    pub async fn make_drawing(&self, vault_id: &str, object_id: &str) -> VaultKeyring {
        let (ring, req) = self.new_key(vault_id, object_id, ObjectKind::Drawing);
        self.put_key(vault_id, object_id, &req).await.unwrap();
        let r = self
            .push(
                vault_id,
                vec![content(&ring, object_id, ObjectKind::Drawing)],
            )
            .await
            .unwrap();
        assert!(r.rejected.is_empty(), "{:?}", r.rejected);
        ring
    }

    /// The vault's membership log as the server has it.
    pub async fn member_log(&self, vault_id: &str) -> Vec<LogEntry> {
        let r: MemberLogResponse = self.api.get(&format!("/vaults/{vault_id}/log")).await;
        r.entries
    }

    /// Sign `body` as the next entry of the vault's log.
    pub async fn sign_next(
        &self,
        vault_id: &str,
        body: notekpr_core::memberlog::LogBody,
    ) -> LogEntry {
        let log = self.member_log(vault_id).await;
        LogEntry::sign(&self.account, &self.id, vault_id, log.last(), body, 1)
    }

    /// Fetch and unwrap this user's vault keys (as any client does on startup).
    pub async fn load_keys(&mut self, vault_id: &str) -> Result<(), u16> {
        let r: VaultKeysResponse = self
            .api
            .call::<(), _>(
                reqwest::Method::GET,
                &format!("/vaults/{vault_id}/keys"),
                None,
            )
            .await
            .map_err(|e| e.0)?;
        let mut ring = VaultKeyring::new(vault_id);
        for e in &r.envelopes {
            ring.insert(
                e.epoch,
                keys::unwrap_vault_key(&self.account, &e.envelope, vault_id, e.epoch, &self.id)
                    .unwrap(),
            );
        }
        let chain = r.chain.iter().map(|c| (c.epoch, c.link.clone())).collect();
        ring.fill_from_chain(&chain).unwrap();
        self.keyrings.insert(vault_id.to_string(), ring);
        Ok(())
    }

    pub fn ring(&self, vault_id: &str) -> &VaultKeyring {
        &self.keyrings[vault_id]
    }

    pub fn encrypt_update(&self, vault_id: &str, object_id: &str, update: &[u8]) -> PushUpdate {
        PushUpdate {
            object_id: object_id.into(),
            client_update_id: random_id(),
            payload: self
                .ring(vault_id)
                .encrypt(Purpose::Update, object_id, update)
                .unwrap(),
            signature: None,
            kind: Default::default(),
        }
    }

    pub async fn push(
        &self,
        vault_id: &str,
        updates: Vec<PushUpdate>,
    ) -> Result<PushResponse, (u16, String)> {
        self.api
            .call(
                reqwest::Method::POST,
                &format!("/vaults/{vault_id}/updates"),
                Some(&PushRequest { updates }),
            )
            .await
    }

    /// Invite someone (by their address) to a vault, or to note
    /// `object_id`, signed as the apps do.
    pub async fn invite(
        &self,
        vault_id: &str,
        object_id: Option<&str>,
        email: &str,
        role: Role,
    ) -> Result<SentInvitation, (u16, String)> {
        let id = random_id();
        let created_at = notekpr_core::now_ms();
        // Signed as the server keeps it (the apps do the same).
        let email = notekpr_core::invitation::normalize_email(email).unwrap_or(email.into());
        let signature = notekpr_core::invitation::sign(
            &self.account,
            &invitation_terms(
                &id,
                vault_id,
                object_id,
                &self.id,
                notekpr_core::invitation::Invitee::Email(&email),
                &role,
                created_at,
            ),
        );
        self.api
            .call(
                reqwest::Method::POST,
                &format!("/vaults/{vault_id}/invitations"),
                Some(&CreateInvitationRequest {
                    id,
                    object_id: object_id.map(Into::into),
                    user_id: None,
                    email: Some(email),
                    role,
                    created_at,
                    signature,
                    with_comments: false,
                    pq_signature: None,
                }),
            )
            .await
    }

    /// Accept invitation `id` (sent to us), signed as the apps do.
    pub async fn accept(&self, id: &str) -> Result<(), (u16, String)> {
        accept_as(&self.api, &self.account, &self.id, id).await
    }

    /// Someone invited by address accepts, and the invitation comes back
    /// accepted: its id and who they are (with their key), as an owner's
    /// app sees them.
    pub async fn invited_and_accepted(
        &self,
        vault_id: &str,
        object_id: Option<&str>,
        with: &str,
        role: Role,
    ) -> Result<(String, PublicUser), (u16, String)> {
        let (api, account, name) = person(with).expect("someone made by new_user");
        let email = format!("{name}@{DEV_EMAIL_DOMAIN}");
        let inv = self.invite(vault_id, object_id, &email, role).await?;
        accept_as(&api, &account, with, &inv.id).await?;
        let list: InvitationsResponse = self.api.get("/invitations").await;
        let sent = list
            .sent
            .into_iter()
            .find(|i| i.id == inv.id)
            .expect("the invitation, accepted");
        Ok((inv.id, sent.accepted.expect("accepted").user))
    }

    /// Share a vault: invite them and, once they accepted, wrap the current
    /// vault key to their key (one's own agents join without).
    pub async fn share(
        &self,
        vault_id: &str,
        with: &str,
        role: Role,
    ) -> Result<MemberInfo, (u16, String)> {
        let (invitation_id, u) = if person(with).is_some() {
            let (id, u) = self
                .invited_and_accepted(vault_id, None, with, role.clone())
                .await?;
            (Some(id), u)
        } else {
            (None, self.api.get(&format!("/users/{with}")).await)
        };
        let public = u.account_key.as_ref().unwrap().verify().unwrap();
        let (epoch, key) = self.ring(vault_id).current().unwrap();
        let env = keys::wrap_vault_key(
            key,
            vault_id,
            epoch,
            with,
            notekpr_core::keys::Recipient::X25519(&public.enc_public),
        )
        .unwrap();
        self.api
            .call(
                reqwest::Method::POST,
                &format!("/vaults/{vault_id}/members"),
                Some(&AddMemberRequest {
                    user_id: with.into(),
                    role,
                    key_envelope: Some(KeyEnvelope {
                        user_id: with.into(),
                        epoch,
                        envelope: env,
                        signature: None,
                        signed_by: None,
                        pq_signature: None,
                    }),
                    log_entry: None,
                    invitation_id,
                }),
            )
            .await
    }

    /// Rotate the vault key to a new epoch for the remaining members.
    pub async fn rotate(&mut self, vault_id: &str) {
        let status = self.rotate_leaving_out(vault_id, &[], true).await;
        assert!((200..300).contains(&status), "rotation refused: {status}");
    }

    /// Rotate a signed vault's key, with the entry committing to the new one.
    pub async fn rotate_signed(&mut self, vault_id: &str) {
        use notekpr_core::memberlog::{LogBody, key_commitment};
        let (mut req, ring) = self.rotation(vault_id, None, &[], true).await;
        let (epoch, key) = ring.current().unwrap();
        let body = LogBody::Rotate {
            epoch,
            key_commit: key_commitment(vault_id, epoch, key),
        };
        req.log_entry = Some(self.sign_next(vault_id, body).await);
        let status = self
            .api
            .status(
                reqwest::Method::POST,
                &format!("/vaults/{vault_id}/keys/rotate"),
                Some(&req),
            )
            .await;
        assert!((200..300).contains(&status), "rotation refused: {status}");
        self.keyrings.insert(vault_id.to_string(), ring);
    }

    /// Rotate the vault key (and every note's) without giving it to `out`,
    /// members and note recipients alike, listing them as left out on
    /// purpose if `declare`. Returns the server's status; the new key is kept
    /// only if it accepted.
    pub async fn rotate_leaving_out(&mut self, vault_id: &str, out: &[&str], declare: bool) -> u16 {
        let (req, ring) = self.rotation(vault_id, None, out, declare).await;
        let status = self
            .api
            .status(
                reqwest::Method::POST,
                &format!("/vaults/{vault_id}/keys/rotate"),
                Some(&req),
            )
            .await;
        if (200..300).contains(&status) {
            self.keyrings.insert(vault_id.to_string(), ring);
        }
        status
    }

    /// Remove a member, with the vault's new key for everyone else (as the
    /// apps do). Returns the server's status; the new key is kept only if it
    /// accepted.
    pub async fn remove(&mut self, vault_id: &str, user_id: &str) -> u16 {
        let (req, ring) = self.rotation(vault_id, Some(user_id), &[], true).await;
        let status = self
            .api
            .status(
                reqwest::Method::DELETE,
                &format!("/vaults/{vault_id}/members/{user_id}"),
                Some(&RemoveMemberRequest {
                    log_entry: None,
                    rotation: Some(req),
                }),
            )
            .await;
        if (200..300).contains(&status) {
            self.keyrings.insert(vault_id.to_string(), ring);
        }
        status
    }

    /// A new vault key (and every note's) for the members but `gone` (being
    /// removed), as [`User::rotate_leaving_out`] describes, with the keyring
    /// that holds it.
    pub async fn rotation(
        &self,
        vault_id: &str,
        gone: Option<&str>,
        out: &[&str],
        declare: bool,
    ) -> (RotateKeysRequest, VaultKeyring) {
        let members: Vec<MemberInfo> = self.api.get(&format!("/vaults/{vault_id}/members")).await;
        let members: Vec<MemberInfo> = members
            .into_iter()
            .filter(|m| Some(m.user.id.as_str()) != gone)
            .collect();
        let (epoch, old) = {
            let (e, k) = self.ring(vault_id).current().unwrap();
            (e, k.clone())
        };
        let new_epoch = epoch + 1;
        let new = VaultKey::generate();
        let left_out = |id: &str| out.contains(&id);
        let envelopes = members
            .iter()
            .filter(|m| !left_out(&m.user.id))
            .filter_map(|m| {
                m.user
                    .account_key
                    .as_ref()
                    .map(|k| (m, k.verify().unwrap()))
            })
            .map(|(m, pk)| KeyEnvelope {
                user_id: m.user.id.clone(),
                epoch: new_epoch,
                envelope: keys::wrap_vault_key(
                    &new,
                    vault_id,
                    new_epoch,
                    &m.user.id,
                    notekpr_core::keys::Recipient::X25519(&pk.enc_public),
                )
                .unwrap(),
                signature: None,
                signed_by: None,
                pq_signature: None,
            })
            .collect();
        let without = |ids: Vec<String>| if declare { ids } else { vec![] };
        let members_out = without(
            members
                .iter()
                .filter(|m| left_out(&m.user.id))
                .map(|m| m.user.id.clone())
                .collect(),
        );
        // Every note with its own key moves on too (R2).
        let vk: VaultKeysResponse = self.api.get(&format!("/vaults/{vault_id}/keys")).await;
        let doc_rings = notekpr_core::engine::object_keyrings(self.ring(vault_id), &vk);
        let mut ring = self.ring(vault_id).clone();
        ring.insert(new_epoch, new.clone());
        let meta = ring.encrypt_meta(br#"{"name":"rotated"}"#).unwrap();
        let mut objects = Vec::new();
        for (oid, doc_ring) in &doc_rings {
            // None for a note deleted for good (still kept for an undo).
            let shares: Vec<ObjectShareInfo> = self
                .api
                .call::<(), _>(
                    reqwest::Method::GET,
                    &format!("/vaults/{vault_id}/objects/{oid}/shares"),
                    None,
                )
                .await
                .unwrap_or_default();
            let (gone, users): (Vec<PublicUser>, Vec<PublicUser>) = shares
                .into_iter()
                .map(|s| s.user)
                .partition(|u| left_out(&u.id));
            let (_, mut update) = notekpr_core::engine::rotate_object_key(
                &ring,
                doc_ring,
                oid,
                &notekpr_core::engine::ObjectMeta::titled("rotated"),
                &users,
                &notekpr_core::engine::KemKeys::none(),
            )
            .unwrap();
            update.without = without(gone.into_iter().map(|u| u.id).collect());
            objects.push(ObjectKeyChange {
                object_id: oid.clone(),
                update,
            });
        }
        let req = RotateKeysRequest {
            new_epoch,
            chain_link: keys::encrypt_chain_link(&new, new_epoch, &old, vault_id),
            encrypted_meta: meta,
            envelopes,
            objects,
            log_entry: None,
            without: members_out,
        };
        (req, ring)
    }

    /// Rebuild a vault's index and notes from the server, decrypting everything.
    pub async fn read_vault(&self, vault_id: &str) -> (IndexDoc, BTreeMap<String, NoteDoc>) {
        let ch: ChangesResponse = self
            .api
            .get(&format!("/vaults/{vault_id}/changes?since=0"))
            .await;
        decode_changes(self.ring(vault_id), &[ch])
    }
}

/// Some content of an object (`kind` said along), encrypted under `ring`.
pub fn content(ring: &VaultKeyring, object_id: &str, kind: ObjectKind) -> PushUpdate {
    let update = NoteDoc::new().set_text("lines and boxes").unwrap();
    PushUpdate {
        object_id: object_id.into(),
        client_update_id: random_id(),
        payload: ring.encrypt(Purpose::Update, object_id, &update).unwrap(),
        signature: None,
        kind,
    }
}

pub fn decode_changes(
    ring: &VaultKeyring,
    pages: &[ChangesResponse],
) -> (IndexDoc, BTreeMap<String, NoteDoc>) {
    let index = IndexDoc::new();
    let mut notes: BTreeMap<String, NoteDoc> = BTreeMap::new();
    let mut apply = |object_id: &str, plain: Vec<u8>| {
        if object_id == INDEX_OBJECT_ID {
            index.apply_update(&plain).unwrap();
        } else {
            notes
                .entry(object_id.to_string())
                .or_default()
                .apply_update(&plain)
                .unwrap();
        }
    };
    for ch in pages {
        for s in &ch.snapshots {
            apply(
                &s.object_id,
                ring.decrypt(Purpose::Snapshot, &s.object_id, &s.payload)
                    .unwrap(),
            );
        }
        for u in &ch.updates {
            apply(
                &u.object_id,
                ring.decrypt(Purpose::Update, &u.object_id, &u.payload)
                    .unwrap(),
            );
        }
    }
    (index, notes)
}

pub struct Ws {
    pub stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    /// The server's mode when it connected (the `mode` after `ready`).
    pub read_only: Option<ReadOnly>,
}

impl Ws {
    pub async fn connect(url: &str, token: &str) -> Ws {
        let (mut stream, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let auth = serde_json::to_string(&ClientMessage::Auth {
            token: token.into(),
            app: Some(app_id("test")),
        })
        .unwrap();
        stream.send(Message::Text(auth.into())).await.unwrap();
        let mut ws = Ws {
            stream,
            read_only: None,
        };
        match ws.recv().await {
            ServerMessage::Ready { .. } => {}
            m => panic!("expected ready, got {m:?}"),
        }
        match ws.recv().await {
            ServerMessage::Mode { read_only } => ws.read_only = read_only,
            m => panic!("expected mode, got {m:?}"),
        }
        ws
    }

    pub async fn send(&mut self, m: &ClientMessage) {
        self.stream
            .send(Message::Text(serde_json::to_string(m).unwrap().into()))
            .await
            .unwrap();
    }

    pub async fn recv(&mut self) -> ServerMessage {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), self.stream.next())
                .await
                .expect("timed out waiting for a websocket message")
                .expect("stream ended")
                .unwrap();
            if let Message::Text(t) = m {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }

    /// Receive until a message matches.
    pub async fn until<T>(&mut self, mut f: impl FnMut(&ServerMessage) -> Option<T>) -> T {
        loop {
            let m = self.recv().await;
            if let Some(t) = f(&m) {
                return t;
            }
        }
    }

    pub async fn expect_silence(&mut self, ms: u64) {
        if let Ok(Some(Ok(Message::Text(t)))) =
            tokio::time::timeout(Duration::from_millis(ms), self.stream.next()).await
        {
            panic!("unexpected message: {t}");
        }
    }
}

/// Give note `o` some content and share it with `with`, as the apps do;
/// returns the note's key.
pub async fn share_note(owner: &User, v: &str, o: &str, with: &User) -> VaultKeyring {
    use notekpr_core::engine;
    let note = NoteDoc::new();
    let u = note.set_text("shared").unwrap();
    let head = owner
        .push(v, vec![owner.encrypt_update(v, o, &u)])
        .await
        .unwrap()
        .head_seq;
    let (ring, req) = engine::start_sharing(
        owner.ring(v),
        o,
        &engine::ObjectMeta::titled("Shared"),
        &note.encode_state(),
        head,
    )
    .unwrap();
    let _: () = owner
        .api
        .put(&format!("/vaults/{v}/objects/{o}/key"), &req)
        .await;
    let (invitation_id, public) = owner
        .invited_and_accepted(v, Some(o), &with.id, Role::Editor)
        .await
        .unwrap();
    let _: ObjectShareInfo = owner
        .api
        .post(
            &format!("/vaults/{v}/objects/{o}/shares"),
            &AddObjectShareRequest {
                user_id: with.id.clone(),
                role: Role::Editor,
                envelope: engine::object_share_envelope(
                    &ring,
                    o,
                    &public,
                    &notekpr_core::engine::KemKeys::none(),
                )
                .unwrap(),
                log_entry: None,
                invitation_id: Some(invitation_id),
            },
        )
        .await;
    ring
}

/// Accept invitation `id` as `user_id` (with their account and session).
pub async fn accept_as(
    api: &Api,
    account: &AccountSecret,
    user_id: &str,
    id: &str,
) -> Result<(), (u16, String)> {
    let list: InvitationsResponse = api.get("/invitations").await;
    let inv = list
        .received
        .into_iter()
        .find(|i| i.id == id)
        .ok_or((404, "no such invitation".to_string()))?;
    let signature =
        notekpr_core::invitation::sign_acceptance(account, &inv.terms().unwrap(), user_id);
    api.call(
        reqwest::Method::POST,
        &format!("/invitations/{id}/accept"),
        Some(&AcceptInvitationRequest {
            signature,
            pq_signature: None,
        }),
    )
    .await
}

/// Note `o` shared with `with` by invitation, as the apps do it, but with
/// the request to finish it left to the caller: the invitation's id and
/// their public profile.
pub async fn note_invitation_accepted(
    owner: &User,
    v: &str,
    o: &str,
    with: &User,
    role: Role,
) -> (String, PublicUser) {
    owner
        .invited_and_accepted(v, Some(o), &with.id, role)
        .await
        .unwrap()
}

pub async fn upload(u: &User, v: &str, id: &str, plain: &[u8]) -> u16 {
    let blob = u.ring(v).encrypt(Purpose::Attachment, id, plain).unwrap();
    u.api
        .raw()
        .put(format!("{}/vaults/{v}/attachments/{id}", u.api.base))
        .bearer_auth(u.api.token.clone().unwrap())
        .body(blob)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// An attachment, decrypted, and the size the response announced.
pub async fn download(u: &User, v: &str, id: &str) -> (Vec<u8>, Option<u64>) {
    let resp = u
        .api
        .raw()
        .get(format!("{}/vaults/{v}/attachments/{id}", u.api.base))
        .bearer_auth(u.api.token.clone().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let len = resp.content_length();
    let bytes = resp.bytes().await.unwrap();
    (
        u.ring(v).decrypt(Purpose::Attachment, id, &bytes).unwrap(),
        len,
    )
}

pub async fn put_attachment(u: &User, v: &str, id: &str) -> u16 {
    let blob = u
        .ring(v)
        .encrypt(Purpose::Attachment, id, b"bytes")
        .unwrap();
    u.api
        .raw()
        .put(format!("{}/vaults/{v}/attachments/{id}", u.api.base))
        .bearer_auth(u.api.token.clone().unwrap())
        .body(blob)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

pub async fn put_key(u: &User, v: &str, o: &str, req: &ObjectKeyUpdate) -> Result<(), u16> {
    u.api
        .call::<_, ()>(
            Method::PUT,
            &format!("/vaults/{v}/objects/{o}/key"),
            Some(req),
        )
        .await
        .map_err(|e| e.0)
}

/// Add `who` to a signed vault as `owner` does: their key and a signed entry.
pub async fn add_signed(owner: &User, v: &str, who: &User, role: Role) -> u16 {
    use notekpr_core::memberlog::{LogBody, LogMember};
    let (epoch, key) = owner.ring(v).current().unwrap();
    let envelope = keys::wrap_vault_key(
        key,
        v,
        epoch,
        &who.id,
        notekpr_core::keys::Recipient::X25519(&who.account.public().enc_public),
    )
    .unwrap();
    let entry = owner
        .sign_next(
            v,
            LogBody::Add {
                member: LogMember::new(&who.id, role.clone(), &who.account.public()),
            },
        )
        .await;
    let invitation = match owner
        .invited_and_accepted(v, None, &who.id, role.clone())
        .await
    {
        Ok((id, _)) => id,
        Err((status, _)) => return status,
    };
    owner
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/members"),
            Some(&AddMemberRequest {
                user_id: who.id.clone(),
                role,
                key_envelope: Some(KeyEnvelope {
                    user_id: who.id.clone(),
                    epoch,
                    envelope,
                    signature: None,
                    signed_by: None,
                    pq_signature: None,
                }),
                log_entry: Some(entry),
                invitation_id: Some(invitation),
            }),
        )
        .await
}

/// `by` gives `who` a role in a signed vault, with the entry that says so.
pub async fn set_role(by: &User, v: &str, who: &User, role: Role) -> u16 {
    use notekpr_core::memberlog::LogBody;
    let body = match role {
        Role::Owner => LogBody::MakeOwner {
            user_id: who.id.clone(),
        },
        _ => LogBody::Role {
            user_id: who.id.clone(),
            role: role.clone(),
        },
    };
    let entry = by.sign_next(v, body).await;
    by.api
        .status(
            Method::PATCH,
            &format!("/vaults/{v}/members/{}", who.id),
            Some(&UpdateMemberRequest {
                role,
                log_entry: Some(entry),
            }),
        )
        .await
}

/// A signed comment on note `note` by `u`, encrypted with `ring` (the vault's
/// or the note's own key).
pub fn comment_update(
    u: &User,
    v: &str,
    note: &str,
    ring: &keys::VaultKeyring,
    body: &str,
) -> PushUpdate {
    use notekpr_core::comments::{Action, Anchor, Record, Signed};
    let record = Record::new(
        &u.id,
        1,
        Action::Comment {
            body: body.into(),
            anchor: Anchor {
                start: vec![1],
                end: vec![2],
                quote: "text".into(),
            },
        },
    );
    let signed = Signed::sign(&u.account, v, note, &record).unwrap();
    let object = comments_object(note);
    PushUpdate {
        payload: ring
            .encrypt(Purpose::Update, &object, &signed.to_payload())
            .unwrap(),
        object_id: object,
        client_update_id: random_id(),
        signature: None,
        kind: Default::default(),
    }
}

pub async fn vault_info(u: &User, v: &str) -> VaultInfo {
    u.api.get(&format!("/vaults/{v}")).await
}
