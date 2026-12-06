//! A signed-in, unlocked profile: API client + account secret + local key,
//! and the network half of vault synchronisation (REST catch-up, pushing
//! pending updates and attachments, compaction, key management, TOFU pins).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use notekpr_core::engine::{self, Applied, PinStatus, VaultMeta, VaultReplica};
use notekpr_core::keys::{AccountPublic, AccountSecret, VaultKeyring};
use notekpr_core::memberlog::{self, KeyCheckError, LogBody, LogEntry, LogError};
use notekpr_core::protocol::*;
use notekpr_sync::SnapshotAction;
use notekpr_sync::members::{self, MemberLog};
use tokio::sync::Mutex;

use crate::api::{Api, ApiError, Credentials};
use crate::profile::{Dirs, Profile, ProfileStore, ServerLimits};
use crate::secrets::{LocalKey, SecretStore};
use crate::store::{VaultStore, valid_id};
use crate::ui;
use crate::vault::{Keys, Vault, merge_applied};

pub type SharedVault = Arc<Mutex<Vault>>;

/// Server pages are capped at 5000; 1000 keeps responses small.
const PAGE: i64 = 1000;

pub struct Session {
    pub profiles: ProfileStore,
    pub profile: Profile,
    pub api: Api,
    pub user_id: String,
    pub kind: PrincipalKind,
    pub(crate) account: AccountSecret,
    pub local_key: Arc<LocalKey>,
    /// `/info` as last fetched ([`Session::server_info`]), and how many
    /// times it was forgotten.
    info: std::sync::Mutex<(u64, Option<Arc<ServerInfo>>)>,
    /// Held while `/info` is fetched: one at a time, so a slower answer
    /// never replaces a later one.
    info_fetch: Mutex<()>,
    /// Held while [`Session::upgrade_pq`] runs: a second call meanwhile
    /// waits for it, then runs.
    upgrading: Mutex<()>,
    limits: std::sync::Mutex<(ServerLimits, bool)>,
    /// Vaults whose pending keys are being renewed (one at a time each).
    renewing: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// Where the person's apps last saw each vault's membership log (the
    /// synced preferences), read once per session.
    synced_heads: std::sync::Mutex<Option<notekpr_sync::members::LogHeads>>,
    /// Vaults whose log we last tried to write post-quantum keys into: the
    /// log's head then, and when (`Session::write_pq_keys`).
    pq_written: std::sync::Mutex<std::collections::HashMap<String, (Vec<u8>, i64)>>,
}

/// What happened during a push.
#[derive(Debug, Default, Clone)]
pub struct PushOutcome {
    pub pushed: usize,
    pub blobs: usize,
    /// Updates still waiting (offline, or not allowed to write).
    pub remaining: usize,
    pub offline: bool,
    /// The server is read-only: everything stays queued until it accepts
    /// changes again.
    pub read_only: bool,
    /// The vault is full: everything stays queued until it has room.
    pub vault_full: bool,
    /// The server holds this person's changes back for this long (their
    /// daily write allowance is used up, or their account is suspended):
    /// everything stays queued, and nothing is sent before then.
    pub held: Option<crate::api::Held>,
    /// Updates set aside in this push because the server can't accept them.
    pub quarantined: usize,
    /// Notes whose set-aside updates went out in a snapshot carrying them.
    pub carried: usize,
}

/// What checking people's post-quantum keys gave ([`Session::check_kem_keys`]).
#[derive(Default)]
pub struct KemCheck {
    pub kem: engine::KemKeys,
    /// Whom nothing may be sealed to, and why.
    pub refused: Vec<(String, notekpr_sync::pq::Refusal)>,
    /// Pins made by the check, not kept yet.
    pub new_pins: std::collections::BTreeMap<String, String>,
}

/// A fetched user whose account key passed verification.
#[derive(Debug, Clone)]
pub struct VerifiedUser {
    pub user: PublicUser,
    pub fingerprint: String,
    pub pin: PinStatus,
}

impl Session {
    /// Open a profile that has completed login (or agent setup).
    pub fn open(dirs: &Dirs, profile: &str) -> Result<Session> {
        let profiles = ProfileStore::new(dirs, profile)?;
        let p = profiles.require()?;
        let user_id = p.user_id.clone().ok_or_else(|| {
            anyhow!("profile '{profile}' is not signed in; run `notekpr --profile {profile} login`")
        })?;
        if p.device_pending {
            bail!(
                "this device is still waiting for approval; run `notekpr --profile {profile} login` again to \
                 finish (approve it from another device, or use your recovery key)"
            );
        }
        let secrets = SecretStore::open(&profiles.data_dir())?;
        // Temporary files left by a crash (never one of a write in progress:
        // those are younger than a minute).
        let stale = Duration::from_secs(60);
        crate::fsutil::remove_stale_temp_files(&profiles.data_dir(), 4, stale);
        crate::fsutil::remove_stale_temp_files(&dirs.profiles_dir(), 1, stale);
        let account = secrets.load_account(&user_id)?.ok_or_else(|| {
            anyhow!(
                "no account keys on this device for profile '{profile}'; run `notekpr --profile {profile} login`"
            )
        })?;
        let creds = match p.kind {
            PrincipalKind::Human => match &p.session_token {
                Some(t) => Credentials::Session(t.clone()),
                None => Credentials::None,
            },
            PrincipalKind::Agent => match &p.agent {
                Some(a) => Credentials::Agent {
                    client_id: a.client_id.clone(),
                    secret_file: a.client_secret_file.clone(),
                },
                None => Credentials::None,
            },
        };
        let api = Api::new(&p.server, creds)?;
        // (limits, whether they are the remembered ones rather than defaults)
        let limits = (
            p.server_limits.unwrap_or_default(),
            p.server_limits.is_some(),
        );
        Ok(Session {
            profiles,
            kind: p.kind,
            profile: p,
            api,
            user_id,
            account,
            local_key: Arc::new(secrets.into_local_key()),
            info: Default::default(),
            info_fetch: Mutex::new(()),
            upgrading: Mutex::new(()),
            limits: std::sync::Mutex::new(limits),
            renewing: Default::default(),
            synced_heads: Default::default(),
            pq_written: Default::default(),
        })
    }

    pub fn account(&self) -> &AccountSecret {
        &self.account
    }

    pub fn fingerprint(&self) -> String {
        self.account.public().fingerprint()
    }

    pub fn name(&self) -> &str {
        &self.profiles.name
    }

    pub fn data_dir(&self) -> PathBuf {
        self.profiles.data_dir()
    }

    /// `/info`: fetched once, and again after [`Session::forget_server_info`].
    /// Also refreshes [`Session::limits`].
    pub async fn server_info(&self) -> Result<Arc<ServerInfo>, ApiError> {
        let known = self.info.lock().unwrap().1.clone();
        let info = match known {
            Some(i) => i,
            None => {
                let _one = self.info_fetch.lock().await;
                let (asked, known) = self.info.lock().unwrap().clone();
                match known {
                    Some(i) => i,
                    None => {
                        let i = Arc::new(self.api.info().await?);
                        // Not kept if forgotten meanwhile: it may be the
                        // server's from before an update.
                        let mut kept = self.info.lock().unwrap();
                        if kept.0 == asked {
                            kept.1 = Some(i.clone());
                        }
                        i
                    }
                }
            }
        };
        let fresh = ServerLimits {
            max_attachment_bytes: info.max_attachment_bytes,
            max_update_bytes: info.max_update_bytes,
            max_snapshot_bytes: info.max_snapshot_bytes,
        };
        let changed = {
            let mut l = self.limits.lock().unwrap();
            let known = std::mem::replace(&mut *l, (fresh, true));
            known != (fresh, true)
        };
        if changed && let Err(e) = self.profiles.update(|p| p.server_limits = Some(fresh)) {
            tracing::debug!("could not remember the server limits: {e:#}");
        }
        Ok(info)
    }

    /// `/info` is asked again next time: the live connection does on every
    /// connect, as the server may have been updated meanwhile.
    pub fn forget_server_info(&self) {
        let mut kept = self.info.lock().unwrap();
        *kept = (kept.0 + 1, None);
    }

    /// The server's size limits without touching the network: as last seen
    /// (remembered in the profile), or the server defaults. Safe to call
    /// while holding a vault lock and offline.
    pub fn limits(&self) -> ServerLimits {
        self.limits.lock().unwrap().0
    }

    fn vaults_dir(&self) -> PathBuf {
        self.data_dir().join("vaults")
    }

    pub fn vault_store(&self, vault_id: &str) -> Result<VaultStore> {
        VaultStore::new(self.vaults_dir(), self.local_key.clone(), vault_id)
    }

    /// Ids of vaults with a local replica.
    pub fn local_vault_ids(&self) -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(self.vaults_dir()) else {
            return vec![];
        };
        let mut v: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| valid_id(n))
            .filter(|n| self.vault_store(n).map(|s| s.exists()).unwrap_or(false))
            .collect();
        v.sort();
        v
    }

    pub fn load_local(&self, vault_id: &str) -> Result<Option<Vault>> {
        let mut v = Vault::load(self.vault_store(vault_id)?)
            .with_context(|| format!("loading the local copy of vault {vault_id}"))?;
        if let Some(v) = &mut v {
            v.set_limits(&self.limits());
        }
        Ok(v)
    }

    // ------------------------------------------------------------ keys

    /// Vault keyring plus the document keyrings of its notes, as the server
    /// gives them: not to be used before they check out against the
    /// vault's membership log ([`Session::verified_keys`]).
    async fn unchecked_keys(&self, vault_id: &str) -> Result<Keys> {
        let r = self.api.vault_keys(vault_id).await?;
        let ring = engine::keyring_from_response(&self.account, &self.user_id, vault_id, &r)?;
        let docs = engine::object_keyrings(&ring, &r);
        Ok(Keys {
            ring,
            docs,
            shared: engine::shared_objects(&r),
            share_from: engine::share_from(&r),
            note_keys: r.shared.is_some(),
        })
    }

    /// The vault's keys, checked against its membership log (fetched and
    /// verified now, which `v` keeps) before anything uses them: a key the
    /// owner never committed to is refused.
    pub async fn verified_keys(&self, v: &mut Vault) -> Result<Keys> {
        let keys = self.unchecked_keys(v.id()).await?;
        self.verify_member_log(v, &keys.ring).await?;
        self.reseal_vault(v.id(), &keys.ring).await;
        Ok(keys)
    }

    /// Seal our own boxes of a vault's keys still sealed with X25519 alone
    /// again, to our KEM key (#77), once the server takes them: only those
    /// holding the keys of `ring`, which the vault's membership log checked.
    /// Failing changes nothing, and is tried again later.
    pub async fn reseal_vault(&self, vault_id: &str, ring: &VaultKeyring) {
        if let Err(e) = self.try_reseal_vault(vault_id, ring).await {
            tracing::warn!(vault = %vault_id, "could not seal your keys again: {e:#}");
        }
    }

    async fn try_reseal_vault(&self, vault_id: &str, ring: &VaultKeyring) -> Result<()> {
        if !self.pq().await? {
            return Ok(());
        }
        let r = match self.api.vault_keys(vault_id).await {
            // No longer ours (a copy kept after leaving): nothing to seal.
            Err(e) if e.is_not_found() => return Ok(()),
            r => r?,
        };
        if !engine::vault_keys_to_reseal(&self.user_id, &r) {
            return Ok(());
        }
        let Some(own) = engine::reseal_vault_keys(&self.account, &self.user_id, vault_id, &r)?
        else {
            return Ok(());
        };
        for e in &own.envelopes {
            let k = notekpr_core::keys::unwrap_vault_key(
                &self.account,
                &e.envelope,
                vault_id,
                e.epoch,
                &self.user_id,
            )?;
            if ring.get(e.epoch).map(|c| c.0) != Some(k.0) {
                bail!("a key the server holds for you isn't the vault's, as checked");
            }
        }
        self.api
            .put::<_, ()>(&format!("/vaults/{vault_id}/keys/own"), &own)
            .await?;
        Ok(())
    }

    /// Open a vault the server listed: the local replica if there is one
    /// (refreshing keys, role and metadata), otherwise a fresh replica (kept
    /// on disk only once its keys checked out).
    pub async fn open_vault(&self, info: &VaultInfo) -> Result<Vault> {
        let store = self.vault_store(&info.id)?;
        let mut v = match Vault::load(store.clone())? {
            Some(v) => v,
            None => {
                let keys = self.unchecked_keys(&info.id).await?;
                let meta =
                    VaultMeta::decrypt(&keys.ring, &info.encrypted_meta).unwrap_or_else(|e| {
                        tracing::warn!("cannot decrypt vault metadata: {e}");
                        VaultMeta::named(&info.id)
                    });
                let replica =
                    VaultReplica::new(&info.id, info.role.clone(), keys.ring.clone(), meta);
                let mut v = Vault::new(store, replica, &info.owner_id, info.archived);
                v.set_keys(keys);
                // Checks the keys (`load_member_log`) before the first save.
                self.apply_info(&mut v, info).await?;
                v.save()?;
                return Ok(v);
            }
        };
        self.apply_info(&mut v, info).await?;
        Ok(v)
    }

    /// Bring role, archive flag, keys and name in line with the server.
    pub async fn apply_info(&self, v: &mut Vault, info: &VaultInfo) -> Result<()> {
        v.set_limits(&self.limits());
        // (Copies from before notes had their own keys learn whether the
        // server keeps them.)
        if v.replica.keyring.current_epoch().unwrap_or(0) < info.key_epoch || !v.outbox.note_keys {
            let keys = self.verified_keys(v).await?;
            v.set_keys(keys);
        }
        v.replica.role = info.role.clone();
        v.owner_id = info.owner_id.clone();
        v.archived = info.archived;
        v.viewers_comment = info.viewers_comment;
        // Only one's own quick notes are taken for them.
        v.kind = if info.is_quick_notes() && !info.is_own_quick_notes(&self.user_id) {
            tracing::warn!(vault = %info.id, "a vault listed as quick notes isn't yours alone; it is shown as a vault");
            VaultKind::Regular
        } else {
            info.kind
        };
        let changed = info.note_limit != v.note_limit || info.drawing_limit != v.drawing_limit;
        v.note_limit = info.note_limit;
        v.drawing_limit = info.drawing_limit;
        v.storage_bytes = info.storage_bytes;
        v.storage_limit_mb = info.storage_limit_mb;
        // A changed limit may have made room for notes or drawings waiting
        // on this device.
        if changed {
            v.room_freed();
        }
        v.read_only = None;
        self.load_member_log(v).await?;
        match VaultMeta::decrypt(&v.replica.keyring, &info.encrypted_meta) {
            Ok(m) => v.set_meta(m),
            Err(e) => tracing::warn!(vault = %info.id, "cannot decrypt vault metadata: {e}"),
        }
        v.mark_state_dirty();
        v.save()
    }

    // ------------------------------------------------------------ membership log

    /// The key a vault's membership log is checked against: its creator's,
    /// who signed its first entry — ours if we made it, else the key that
    /// entry pins for them, checked against our pin for that person (trust
    /// on first use). `None`: no log yet.
    fn creator_key(&self, entries: &[LogEntry]) -> Result<Option<AccountPublic>> {
        if entries.is_empty() {
            return Ok(None);
        }
        let (creator, key) = memberlog::creator(entries).ok_or_else(|| {
            anyhow!(
                "SECURITY: a vault's membership history doesn't start as it should. The server may have \
                 been tampered with; tell the vault's owners and your administrator"
            )
        })?;
        if creator == self.user_id {
            return Ok(Some(self.account.public()));
        }
        let pin = self
            .profiles
            .update(|p| engine::check_pin(&mut p.pins, &creator, &key.fingerprint()))?;
        if pin == PinStatus::Changed {
            bail!(
                "SECURITY: the account key of the person who created a vault changed since it was pinned \
                 (now {}). Its membership changes can't be trusted until you verify the new key with them",
                key.fingerprint()
            );
        }
        Ok(Some(key))
    }

    /// Fetch and verify a vault's membership log, and check the vault keys
    /// we hold against the owner's commitments. Owners start the log of a
    /// vault that has none (a checkpoint of the current members).
    pub async fn load_member_log(&self, v: &mut Vault) -> Result<Applied> {
        let id = v.id().to_string();
        let ring = v.replica.keyring.clone();
        self.verify_member_log(v, &ring).await?;
        if v.role() == Role::Owner && v.read_only.is_none() {
            if !v.log.has_log()
                && let Err(e) = self.start_member_log(v).await
            {
                tracing::warn!(vault = %id, "could not start the membership log: {e:#}");
            }
            // Our own keys first (#79): then what we sign needs both halves.
            if let Err(e) = self.write_pq_keys(v).await {
                tracing::warn!(vault = %id, "could not write down post-quantum keys: {e:#}");
            }
            if v.log.needs_signatures()
                && let Err(e) = self.require_signatures(v).await
            {
                tracing::warn!(vault = %id, "could not require signed changes: {e:#}");
            }
            // And those of whom that signed in.
            if let Err(e) = self.write_pq_keys(v).await {
                tracing::warn!(vault = %id, "could not write down post-quantum keys: {e:#}");
            }
            if let Err(e) = self.sign_missing_grants(v).await {
                tracing::warn!(vault = %id, "could not sign note keys: {e:#}");
            }
        }
        // Content is checked against who may write it from now on.
        let authors = v.log.authors();
        Ok(v.set_authors(authors))
    }

    /// Fetch the vault's log, verify it, and check `ring` (the vault keys
    /// we hold, or are about to) against it.
    async fn verify_member_log(&self, v: &mut Vault, ring: &VaultKeyring) -> Result<()> {
        let id = v.id().to_string();
        // Where our other apps saw it last, for a device that never did.
        let synced = self.synced_head(&id).await;
        for attempt in 0..2 {
            let entries = self
                .api
                .get::<MemberLogResponse>(&format!("/vaults/{id}/log"))
                .await?
                .entries;
            // Without entries there's nothing the key checks.
            let anchor = self
                .creator_key(&entries)?
                .unwrap_or_else(|| self.account.public());
            let seen = v.log_seen.clone();
            let log = MemberLog::verify(
                &id,
                &anchor,
                entries,
                seen.as_ref().map(|(s, h)| (*s, h.as_slice())),
            )
            .map_err(|e| match e {
                LogError::Newer(_) => anyhow!(
                    "who is in vault '{}' was changed by a newer version of notekpr: update notekpr to use \
                     it (nothing was changed here)",
                    v.name()
                ),
                e => anyhow!(
                    "SECURITY: the membership history of vault '{}' does not check out ({e}). The server may \
                     have been tampered with; nothing was changed. Tell the vault's owner and your administrator",
                    v.name()
                ),
            })?;
            if let Some(head) = &synced {
                log.check_head(head).map_err(|e| {
                    anyhow!(
                        "SECURITY: the membership history of vault '{}' does not check out ({e}): it no \
                         longer has what your apps saw before. The server may have been tampered with; nothing \
                         was changed. Tell the vault's owner and your administrator",
                        v.name()
                    )
                })?;
            }
            self.check_log_pq(&log, v.name()).await?;
            match log.check_keyring(ring) {
                Ok(()) => {
                    v.log_seen = log.head();
                    v.log = log;
                    v.mark_state_dirty();
                    self.save_synced_head(&id, v.log_seen.clone()).await;
                    break;
                }
                // A rotation between our reads of the keys and the log.
                Err(KeyCheckError::Unannounced(_)) if attempt == 0 => continue,
                Err(e) => bail!(
                    "SECURITY: {e} (vault '{}'). The server may be trying to read new notes; this vault is \
                     not used until that is resolved. Tell the vault's owner and your administrator",
                    v.name()
                ),
            }
        }
        Ok(())
    }

    /// Where the person's apps last saw the vault's log (`None`: nowhere, or
    /// the preferences can't be read now).
    async fn synced_head(&self, vault_id: &str) -> Option<notekpr_sync::members::LogHead> {
        let cached = self.synced_heads.lock().unwrap().clone();
        let heads = match cached {
            Some(h) => h,
            None => {
                let h = crate::prefs::log_heads(self).await.ok()?;
                *self.synced_heads.lock().unwrap() = Some(h.clone());
                h
            }
        };
        heads.get(vault_id).cloned()
    }

    /// Save where a verified log stands for the person's other apps, if they
    /// don't know a further head (a failure only means they know less).
    async fn save_synced_head(&self, vault_id: &str, head: Option<(u64, Vec<u8>)>) {
        let Some(head) = head else { return };
        let known = self
            .synced_heads
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|h| h.get(vault_id).map(|h| h.seq));
        if known.is_some_and(|seq| seq >= head.0) {
            return;
        }
        match crate::prefs::save_log_head(self, vault_id, head.clone()).await {
            Ok(()) => {
                if let Some(h) = self.synced_heads.lock().unwrap().as_mut() {
                    notekpr_sync::members::note_head(h, vault_id, Some(head));
                }
            }
            Err(e) => {
                tracing::warn!(vault = %vault_id, "could not save where its membership log stands: {e:#}")
            }
        }
    }

    /// The post-quantum keys a verified log gives people (#79), every pair
    /// it ever gave, against ours and our pins: other keys are refused like
    /// a changed key; whoever had no pin yet is pinned.
    async fn check_log_pq(&self, log: &MemberLog, vault: &str) -> Result<()> {
        let Some(state) = &log.state else {
            return Ok(());
        };
        self.check_pq_bindings(state.pq_bindings()).await.map_err(|who| {
            anyhow!(
                "SECURITY: the membership history of vault '{vault}' gives {who} other post-quantum \
                 keys than the ones known for them. The server may have been tampered with; nothing \
                 was changed. Tell the vault's owner and your administrator"
            )
        })
    }

    /// Key pairs a log or an owner proof gives people against ours and our
    /// pins (`memberlog::check_pq_pins`), keeping the new pins. `Err`: who
    /// has other keys than pinned.
    pub async fn check_pq_bindings<'a>(
        &self,
        bindings: impl IntoIterator<Item = memberlog::PqBinding<'a>>,
    ) -> std::result::Result<(), String> {
        let (account_pins, mut pq_pins) = self
            .profiles
            .update(|p| {
                let mut pins = p.synced_trust.pins.clone();
                members::keep_known(&mut pins, &p.pins);
                let mut pq = p.synced_trust.pq_pins.clone();
                members::keep_known(&mut pq, &p.pq_pins);
                (pins, pq)
            })
            .map_err(|e| e.to_string())?;
        let before = pq_pins.clone();
        let me = (
            self.user_id.as_str(),
            &self.account.public(),
            &self.account.pq_public(),
        );
        memberlog::check_pq_pins(bindings, me, &account_pins, &mut pq_pins)?;
        let new: Vec<(String, String)> = pq_pins
            .into_iter()
            .filter(|(k, _)| !before.contains_key(k))
            .collect();
        if !new.is_empty() {
            self.profiles
                .update(|p| {
                    for (k, v) in new {
                        p.pq_pins.entry(k).or_insert(v);
                    }
                })
                .map_err(|e| e.to_string())?;
            if let Err(e) = self.share_pq_trust().await {
                tracing::warn!("could not save the pins in your settings: {e:#}");
            }
        }
        Ok(())
    }

    /// Whether what failed a check (an owner proof, a grant) may be a server
    /// from before hybrid signatures still answering during an update: it
    /// rebuilds proofs without what it doesn't know (#79). Asks `/info`
    /// again; such a server doesn't list them, though one of our apps saw
    /// them listed. Wait and try again then, rather than raise an alarm.
    pub async fn draining_older_server(&self) -> bool {
        self.forget_server_info();
        let seen = self
            .profiles
            .update(|p| p.hybrid_seen || p.synced_trust.hybrid_seen)
            .unwrap_or(false);
        match self.server_info().await {
            Ok(info) => seen && !info.takes_hybrid(),
            Err(_) => false,
        }
    }

    /// Owner: write into the vault's log the post-quantum keys of whoever it
    /// lists without (#79): ours first, then other owners', members' and
    /// those of people notes are shared with, as the server shows them,
    /// checked against the account keys the log has and our pins. Once a
    /// try at a log's head, or an hour later (someone may have keys now).
    async fn write_pq_keys(&self, v: &mut Vault) -> Result<()> {
        if !v.log.lacks_pq() || v.role() != Role::Owner || !self.hybrid().await? {
            return Ok(());
        }
        let id = v.id().to_string();
        let head = v.log.head().map(|(_, h)| h).unwrap_or_default();
        let now = notekpr_core::now_ms();
        {
            let mut tried = self.pq_written.lock().unwrap();
            if tried
                .get(&id)
                .is_some_and(|(h, at)| *h == head && now - at < 3_600_000)
            {
                return Ok(());
            }
            tried.insert(id.clone(), (head, now));
        }
        let state = v.log.state.clone().expect("a log lacking keys");
        let lacking = state.lacking_pq();
        // Our own keys must be on the server before an entry gives them.
        if lacking.iter().any(|m| m.user_id == self.user_id) {
            self.publish_pq_keys().await?;
        }
        let mut shown = std::collections::BTreeMap::new();
        let others = lacking.iter().filter(|m| m.user_id != self.user_id);
        if others.clone().any(|m| state.member(&m.user_id).is_some()) {
            let all: Vec<AccountPqKeys> = self
                .api
                .get(&format!("/vaults/{id}/pq-keys"))
                .await
                .context("fetching the vault's members' post-quantum keys")?;
            shown.extend(all.into_iter().map(|k| (k.user_id.clone(), k)));
        }
        for m in others.filter(|m| state.member(&m.user_id).is_none()) {
            if let Some(k) = self.shown_pq_keys(&m.user_id).await? {
                shown.insert(m.user_id.clone(), k);
            }
        }
        let mut pins = self.pq_pins()?;
        let before = pins.clone();
        let (bodies, refused) = notekpr_sync::pq::pq_keys_entries(
            &state,
            &self.user_id,
            &self.account,
            &shown,
            &mut pins,
        );
        // Nothing is sealed to keys that don't check out either, and someone
        // who reset their account shows keys the log's account key doesn't
        // vouch for until an owner pins their new one: not alarmed.
        for (who, why) in &refused {
            tracing::warn!(vault = %id, "not writing down the post-quantum keys of {who}: {why:?}");
        }
        let new_pins = pins
            .into_iter()
            .filter(|(k, _)| !before.contains_key(k))
            .collect();
        self.keep_kem_pins(&KemCheck {
            new_pins,
            ..KemCheck::default()
        })
        .await?;
        // An owner's keys only once every grant without its second half was
        // signed again (#79): once they're in the log, the people a note is
        // shared with need both halves of that owner's grants. The vault's
        // keys fetched first, so the shared notes and their keys are
        // current (another app may have shared one meanwhile).
        let (owners, mut bodies) = notekpr_sync::pq::owners_keys_apart(&state, bodies);
        if !owners.is_empty() {
            // Our own invitations' second halves too, before our keys are in
            // the log (an owner's app then needs both to add anyone by them).
            let halves = async {
                let list: InvitationsResponse = self.api.get("/invitations").await?;
                crate::invitations::add_pq_halves(self, &list).await
            };
            if let Err(e) = halves.await {
                tracing::warn!("adding the second halves of invitations: {e:#}");
            }
            let repaired = async {
                let keys = self.verified_keys(v).await?;
                v.set_keys(keys);
                self.sign_missing_grants(v).await
            };
            match repaired.await {
                Ok(()) => bodies = owners.into_iter().chain(bodies).collect(),
                Err(e) => tracing::warn!(
                    vault = %id,
                    "owners' post-quantum keys not written down yet: note keys not all signed again: {e:#}"
                ),
            }
        }
        for body in bodies {
            self.append_log(v, body).await?;
        }
        // Tried at the head that leaves us: whoever still lacks keys has
        // none to write down yet.
        if let Some((_, h)) = v.log.head() {
            self.pq_written.lock().unwrap().insert(id, (h, now));
        }
        Ok(())
    }

    /// [`Session::write_pq_keys`] now, whenever it last tried (before
    /// making someone an owner, who must have keys in the log once we do).
    pub async fn write_pq_keys_now(&self, v: &mut Vault) -> Result<()> {
        self.pq_written.lock().unwrap().remove(v.id());
        self.write_pq_keys(v).await
    }

    /// Someone's post-quantum keys as the server shows them, if they check
    /// out with their account key (as shown, self-signed) and are the ones
    /// pinned for them (#79): what a second half of their signature is
    /// checked with. `None`: not pinned, not shown, or not those.
    pub async fn pinned_pq_keys(&self, user: &PublicUser) -> Option<notekpr_core::keys::AccountPq> {
        let pin = self.pq_pins().ok()?.get(&user.id).cloned()?;
        let key = user
            .account_key
            .as_ref()
            .filter(|k| k.user_id == user.id)?
            .verify()
            .ok()?;
        let pq = self
            .shown_pq_keys(&user.id)
            .await
            .ok()??
            .verify(&key)
            .ok()?;
        (pq.pin() == pin).then_some(pq)
    }

    /// After accepting someone's changed account key (they reset their
    /// account): pin their new post-quantum keys too, as the server shows
    /// them and their new account key vouches for them. The pin made with
    /// their old account would refuse them otherwise.
    pub async fn repin_pq(&self, user: &PublicUser) -> Result<()> {
        let Some(key) = user
            .account_key
            .as_ref()
            .filter(|k| k.user_id == user.id)
            .and_then(|k| k.verify().ok())
        else {
            return Ok(());
        };
        let Some(pq) = self
            .shown_pq_keys(&user.id)
            .await?
            .filter(|k| k.user_id == user.id)
            .and_then(|k| k.verify(&key).ok())
        else {
            return Ok(());
        };
        self.profiles
            .update(|p| p.pq_pins.insert(user.id.clone(), pq.pin()))?;
        if let Err(e) = self.share_pq_trust().await {
            tracing::warn!("could not save the pins in your settings: {e:#}");
        }
        Ok(())
    }

    /// Owner: sign `body` into the vault's log (`POST /vaults/{v}/log`).
    async fn append_log(&self, v: &mut Vault, body: LogBody) -> Result<()> {
        let id = v.id().to_string();
        self.log_sendable(&v.log).await?;
        let entry = v
            .log
            .next(
                &self.account,
                &self.user_id,
                &id,
                body,
                notekpr_core::now_ms(),
            )
            .ok_or_else(|| anyhow!("the vault has no membership log"))?;
        self.api
            .post::<_, ()>(&format!("/vaults/{id}/log"), &AppendLogRequest { entry })
            .await?;
        let ring = v.replica.keyring.clone();
        self.verify_member_log(v, &ring).await
    }

    /// Owner: sign the keys of shared notes given before grants were signed,
    /// so the people they are shared with can use them.
    async fn sign_missing_grants(&self, v: &mut Vault) -> Result<()> {
        let id = v.id().to_string();
        let hybrid = self.hybrid().await?;
        for oid in v.replica.shared.clone() {
            let Some(ring) = v.replica.doc_keys.get(&oid).cloned() else {
                bail!("the key of a shared note isn't here");
            };
            let shares: Vec<ObjectShareInfo> = match self
                .api
                .get(&format!("/vaults/{id}/objects/{oid}/shares"))
                .await
            {
                Ok(s) => s,
                Err(e) if e.is_not_found() => continue,
                Err(e) => return Err(e.into()),
            };
            let grants = members::missing_grant_signatures(
                &self.account,
                &v.log,
                &id,
                &oid,
                &ring,
                &shares,
                hybrid,
            );
            for grants in grants.chunks(members::GRANTS_PER_REQUEST) {
                self.api
                    .put::<_, ()>(
                        &format!("/vaults/{id}/objects/{oid}/keys/signatures"),
                        &SignGrantsRequest {
                            grants: grants.to_vec(),
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// Owner: from now on, require every change to be signed by its author.
    /// The people single notes are already shared with are signed into the
    /// log first (their keys checked against our pins), so their edits keep
    /// counting.
    async fn require_signatures(&self, v: &mut Vault) -> Result<()> {
        let id = v.id().to_string();
        for oid in v.replica.shared.clone() {
            let shares: Vec<ObjectShareInfo> = match self
                .api
                .get(&format!("/vaults/{id}/objects/{oid}/shares"))
                .await
            {
                Ok(s) => s,
                Err(e) if e.is_not_found() => continue,
                Err(e) => return Err(e.into()),
            };
            for sh in shares {
                let Some(vu) = self.verify_user(&sh.user)? else {
                    continue;
                };
                if vu.pin == PinStatus::Changed {
                    bail!(
                        "the account key of {} changed since it was pinned; verify it before their edits can count",
                        sh.user.display_name
                    );
                }
                let key = sh.user.account_key.as_ref().expect("verified").verify()?;
                if !v.log.has_share(&oid, &sh.user.id, &sh.role, &key) {
                    // With the post-quantum keys the log has for them, if
                    // any; others are written down after (`write_pq_keys`).
                    let member = v.log.listing(
                        &sh.user.id,
                        sh.role.clone(),
                        Some(&key),
                        &engine::KemKeys::none(),
                        false,
                    );
                    self.append_log(
                        v,
                        LogBody::Share {
                            object_id: oid.clone(),
                            member,
                        },
                    )
                    .await?;
                }
            }
        }
        let head = self.api.vault(&id).await?.head_seq;
        self.append_log(v, LogBody::RequireSigned { from_seq: head })
            .await
    }

    /// A vault we just made: every change to it signed by its author from
    /// its start. The server stores that with it (`signed_from_start`); if
    /// it didn't (an older server, or one leaving it out), we sign it now:
    /// never a later cut-off, which would exempt whatever the server places
    /// before it.
    pub async fn sign_new_vault(&self, v: &mut Vault) -> Result<()> {
        let ring = v.replica.keyring.clone();
        self.verify_member_log(v, &ring).await?;
        if !v.log.has_log() {
            self.start_member_log(v).await?;
        }
        if v.log.needs_signatures() {
            self.append_log(v, LogBody::RequireSigned { from_seq: 0 })
                .await?;
        }
        Ok(())
    }

    /// Owner: sign a checkpoint of the members as they are now (their keys
    /// checked against our pins) to start the vault's membership log.
    async fn start_member_log(&self, v: &mut Vault) -> Result<()> {
        let id = v.id().to_string();
        let members = self.api.members(&id).await?;
        // The checkpoint vouches for everyone's key: never for a changed one.
        let (_, changed) =
            self.split_changed_keys(members.iter().map(|m| m.user.clone()).collect());
        if let Some(u) = changed.first() {
            bail!(
                "the account key of {} changed since it was pinned; not starting the vault's membership \
                 log. Verify it with them, then re-share with --accept-new-key and run this again",
                u.display_name
            );
        }
        let list: Vec<(String, Role, Option<AccountPublic>)> = members
            .iter()
            .map(|m| {
                (
                    m.user.id.clone(),
                    m.role.clone(),
                    m.user.account_key.as_ref().and_then(|k| k.verify().ok()),
                )
            })
            .collect();
        let body = members::checkpoint(&id, &v.replica.keyring, &list)
            .ok_or_else(|| anyhow!("no vault key"))?;
        let entry = v
            .log
            .next(
                &self.account,
                &self.user_id,
                &id,
                body,
                notekpr_core::now_ms(),
            )
            .ok_or_else(|| anyhow!("the vault has a membership log already"))?;
        self.api
            .post::<_, ()>(
                &format!("/vaults/{id}/log"),
                &AppendLogRequest {
                    entry: entry.clone(),
                },
            )
            .await?;
        v.log = MemberLog::verify(&id, &self.account.public(), vec![entry], None)?;
        v.log_seen = v.log.head();
        v.mark_state_dirty();
        Ok(())
    }

    /// [`Session::load_member_log`] for an open vault (after a change).
    /// Returns what content that waited for it could be applied.
    pub async fn reload_member_log(&self, vault: &SharedVault) -> Result<Applied> {
        let mut v = vault.lock().await;
        let a = self.load_member_log(&mut v).await?;
        v.save()?;
        Ok(a)
    }

    /// Owner: pin a member's (new) account key in the vault's log, after the
    /// caller checked it against our pin.
    pub async fn pin_member_key(
        &self,
        vault: &SharedVault,
        user_id: &str,
        role: Role,
        key: &AccountPublic,
    ) -> Result<()> {
        let (kem, _) = self
            .kem_keys(None, None, &[], &[(user_id.to_string(), key.clone())])
            .await?;
        let hybrid = self.hybrid().await?;
        let member = vault
            .lock()
            .await
            .log
            .listing(user_id, role, Some(key), &kem, hybrid);
        let Some(entry) = self.log_entry(vault, LogBody::Rekey { member }).await else {
            return Ok(());
        };
        let id = vault.lock().await.id().to_string();
        self.api
            .post::<_, ()>(&format!("/vaults/{id}/log"), &AppendLogRequest { entry })
            .await?;
        self.reload_member_log(vault).await.map(|_| ())
    }

    /// Whether an entry for `log` may go to the server now (#79): a log with
    /// post-quantum keys or signatures, only to one that takes hybrid
    /// signatures (`MemberLog::sendable`).
    async fn log_sendable(&self, log: &MemberLog) -> Result<()> {
        if !log.has_pq() || self.hybrid().await? {
            return Ok(());
        }
        bail!(
            "the server doesn't take post-quantum signatures, which this vault's membership history \
             has: nothing is changed in it until it does again"
        )
    }

    /// Sign `body` as the vault's next membership log entry (`None`: the
    /// vault has no log yet, older servers; or one that can't take it,
    /// [`Session::log_sendable`]: a request without it is refused).
    pub async fn log_entry(&self, vault: &SharedVault, body: LogBody) -> Option<LogEntry> {
        let v = vault.lock().await;
        if let Err(e) = self.log_sendable(&v.log).await {
            tracing::warn!("{e:#}");
            return None;
        }
        v.log.next(
            &self.account,
            &self.user_id,
            v.id(),
            body,
            notekpr_core::now_ms(),
        )
    }

    pub async fn refresh_keys(&self, vault: &SharedVault) -> Result<()> {
        let mut v = vault.lock().await;
        let keys = self.verified_keys(&mut v).await?;
        v.set_keys(keys);
        v.save()
    }

    /// Reload one note's keys (it got or rotated its own key), or the whole
    /// vault's from servers that can't hand out one note's keys to members.
    pub async fn refresh_note_keys(&self, vault: &SharedVault, object_id: &str) -> Result<()> {
        let (id, ring) = {
            let v = vault.lock().await;
            (v.id().to_string(), v.replica.keyring.clone())
        };
        let r: ObjectKeysResponse = match self
            .api
            .get(&format!("/vaults/{id}/objects/{object_id}/keys"))
            .await
        {
            Ok(r) => r,
            Err(e) if e.is_not_found() => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        match engine::object_keyring_for_member(&ring, &r) {
            Some(doc) => {
                let mut v = vault.lock().await;
                v.set_note_keys(object_id, doc, r.shared.unwrap_or(false));
                v.save()
            }
            None => self.refresh_keys(vault).await,
        }
    }

    pub async fn refresh_vault(&self, vault: &SharedVault) -> Result<()> {
        let id = vault.lock().await.id().to_string();
        let info = self.api.vault(&id).await?;
        let mut v = vault.lock().await;
        self.apply_info(&mut v, &info).await
    }

    // ------------------------------------------------------------ sync

    /// Fetch everything after the local cursor over REST (one-shot commands).
    pub async fn catch_up(&self, vault: &SharedVault) -> Result<Applied, ApiError> {
        let (id, mut since) = {
            let v = vault.lock().await;
            (v.id().to_string(), v.replica.seq)
        };
        let mut first = true;
        let mut all = Applied::default();
        loop {
            let ch = self.api.changes(&id, since, PAGE, first).await?;
            let mut v = vault.lock().await;
            if v.check_rollback(ch.head_seq) {
                since = v.replica.seq;
                first = true;
                continue;
            }
            first = false;
            merge_applied(&mut all, v.apply_changes(&ch));
            since = ch.next_since;
            if !ch.has_more {
                v.last_sync = Some(notekpr_core::now_ms());
                if let Err(e) = v.save() {
                    ui::warn(&format!("could not save the local copy: {e:#}"));
                }
                let needs_log = v.replica.needs_log();
                drop(v);
                // Some content is by someone our copy of the membership log
                // doesn't know yet: reload it and check again.
                if needs_log && let Err(e) = self.reload_member_log(vault).await {
                    ui::warn(&format!("could not reload the membership log: {e:#}"));
                }
                // Some content needs a key we don't have yet (a note got its own
                // key, or the vault key rotated): fetch keys and replay it.
                if vault.lock().await.replica.needs_keys()
                    && let Err(e) = self.refresh_keys(vault).await
                {
                    ui::warn(&format!("could not refresh keys: {e:#}"));
                }
                // Deleting notes for good was undone: fetch them again.
                for o in all.restored.clone() {
                    merge_applied(&mut all, self.fetch_restored(vault, &o).await?);
                }
                return Ok(all);
            }
        }
    }

    /// Fetch the changes of a note whose deletion for good was undone, from
    /// the start, and apply them. Until it is done, the vault's cursor stays
    /// before the undo: on failure, the next catch-up brings it again.
    pub async fn fetch_restored(
        &self,
        vault: &SharedVault,
        object_id: &str,
    ) -> Result<Applied, ApiError> {
        let id = vault.lock().await.id().to_string();
        let mut all = Applied::default();
        let (mut since, mut snapshots) = (0, true);
        loop {
            let page: ChangesResponse = match self
                .api
                .get(&format!(
                    "/vaults/{id}/objects/{object_id}/changes?since={since}&snapshots={snapshots}"
                ))
                .await
            {
                Ok(p) => p,
                // Deleted again, or no longer ours to read.
                Err(e) if e.is_not_found() => break,
                Err(e) => return Err(e),
            };
            merge_applied(
                &mut all,
                vault.lock().await.apply_restored(object_id, &page),
            );
            if !page.has_more {
                break;
            }
            since = page.next_since;
            snapshots = false;
        }
        let mut v = vault.lock().await;
        v.restored(object_id);
        if let Err(e) = v.save() {
            ui::warn(&format!("could not save the local copy: {e:#}"));
        }
        drop(v);
        if vault.lock().await.replica.needs_keys()
            && let Err(e) = self.refresh_keys(vault).await
        {
            ui::warn(&format!("could not refresh keys: {e:#}"));
        }
        Ok(all)
    }

    /// Upload pending attachments, then pending updates in batches.
    /// Network failures leave everything queued (and report `offline`).
    pub async fn push(&self, vault: &SharedVault) -> Result<PushOutcome> {
        let mut out = PushOutcome::default();
        let (id, blobs, locked, writable) = {
            let v = vault.lock().await;
            (
                v.id().to_string(),
                v.pending_blobs.clone(),
                v.read_only.is_some(),
                v.replica.can_write(),
            )
        };
        if locked {
            out.remaining = vault.lock().await.replica.pending.len();
            return Ok(out);
        }
        // Until the live connection says it has room (one-off commands try).
        if vault.lock().await.full {
            out.vault_full = true;
            out.remaining = vault.lock().await.replica.pending.len();
            return Ok(out);
        }
        // Viewers send comments only (the outbox's plan picks them).
        for blob in blobs.into_iter().filter(|_| writable) {
            let ct = vault.lock().await.store().load_blob(&blob)?;
            let Some(ct) = ct else {
                tracing::warn!("a queued attachment is missing from the local cache");
                vault.lock().await.pending_blobs.remove(&blob);
                continue;
            };
            match self
                .api
                .put_bytes(&format!("/vaults/{id}/attachments/{blob}"), &ct)
                .await
            {
                Ok(()) => {
                    let mut v = vault.lock().await;
                    v.pending_blobs.remove(&blob);
                    v.mark_state_dirty();
                    v.save()?;
                    out.blobs += 1;
                }
                // (Before `is_offline`: a 507, but no outage.)
                Err(e) if e.is_vault_full() => {
                    let mut v = vault.lock().await;
                    v.full = true;
                    out.vault_full = true;
                    out.remaining = v.replica.pending.len();
                    return Ok(out);
                }
                Err(e) if e.held().is_some() => {
                    out.held = e.held();
                    out.remaining = vault.lock().await.replica.pending.len();
                    return Ok(out);
                }
                Err(e) if e.is_read_only() || e.is_offline() => {
                    out.read_only = e.is_read_only();
                    out.offline = !out.read_only;
                    out.remaining = vault.lock().await.replica.pending.len();
                    return Ok(out);
                }
                Err(e) => return Err(anyhow!(e).context("uploading an attachment")),
            }
        }
        let mut rekeyed = false;
        // Known even offline (remembered), never "unlimited".
        let limits = self.limits();
        {
            let mut v = vault.lock().await;
            v.set_limits(&limits);
            v.new_push_session();
        }
        'rounds: loop {
            let plan = {
                let mut v = vault.lock().await;
                let plan = v.plan_push();
                if !plan.held.is_empty() {
                    out.quarantined += plan.held.len();
                    warn_held(&v, &plan.held, limits.max_update_bytes as usize);
                }
                v.save()?;
                plan
            };
            if plan.is_empty() {
                break;
            }
            // New notes' own keys first; their content follows next round.
            for k in &plan.register {
                let path = format!("/vaults/{id}/objects/{}/key", k.object_id);
                match self.api.put::<_, ()>(&path, &k.update).await {
                    Ok(()) => {
                        let mut v = vault.lock().await;
                        v.key_registered(&k.object_id);
                        v.save()?;
                    }
                    Err(e) if e.is_read_only() => {
                        out.read_only = true;
                        break 'rounds;
                    }
                    Err(e) if e.is_offline() => {
                        out.offline = true;
                        break 'rounds;
                    }
                    Err(e) if e.held().is_some() => {
                        out.held = e.held();
                        break 'rounds;
                    }
                    // No room in the quick notes, or for another drawing:
                    // it waits on this device until there is.
                    Err(e) if e.is_limit_reached() => {
                        let mut v = vault.lock().await;
                        if v.is_quick_notes() {
                            v.outbox.key_without_room(&k.object_id);
                            ui::warn(&format!(
                                "{} A new quick note stays on this device until then.",
                                e.message()
                            ));
                        } else if k.update.kind == ObjectKind::Drawing {
                            v.outbox.key_without_room(&k.object_id);
                            ui::warn(&format!(
                                "{} The new drawing stays on this device until then.",
                                e.message()
                            ));
                        } else {
                            v.key_refused(&k.object_id);
                        }
                        v.save()?;
                    }
                    // Wrapped under a vault key that was replaced meanwhile:
                    // with fresh keys, a new key under the current one.
                    Err(e) if e.status() == Some(412) => {
                        self.refresh_keys(vault).await?;
                        let mut v = vault.lock().await;
                        v.key_refused(&k.object_id);
                        v.save()?;
                    }
                    // Refused (403: e.g. no write access any more, which the
                    // pushes below find out). Perhaps it is registered and
                    // the answer got lost: fresh keys show
                    // (`Outbox::keys_reloaded`).
                    Err(e) if matches!(e.status(), Some(400 | 403 | 409)) => {
                        self.refresh_keys(vault).await?;
                        let mut v = vault.lock().await;
                        if v.outbox.waits_for_key(&k.object_id) {
                            tracing::warn!(vault = %id, "the server refused a new note's own key ({e}); it is encrypted with the vault key instead");
                            v.key_refused(&k.object_id);
                        }
                        v.save()?;
                    }
                    Err(e) if e.status() == Some(404) => {
                        return Err(anyhow!(e)
                            .context("the vault no longer exists or you lost access to it"));
                    }
                    Err(e) => return Err(anyhow!(e).context("registering a new note's key")),
                }
            }
            let mut planned = plan.pushes;
            members::sign_pushes(&self.account, &id, &mut planned);
            let mut pushes = planned.into_iter();
            while let Some(batch) = pushes.next() {
                let ids: Vec<String> = batch.iter().map(|p| p.client_update_id.clone()).collect();
                // Whatever was not delivered goes out in a later round.
                let not_sent =
                    |v: &mut crate::vault::Vault, rest: std::vec::IntoIter<Vec<PushUpdate>>| {
                        v.not_sent(&ids);
                        for b in rest {
                            let rest_ids: Vec<String> =
                                b.iter().map(|p| p.client_update_id.clone()).collect();
                            v.not_sent(&rest_ids);
                        }
                    };
                match self.api.push(&id, batch).await {
                    Ok(resp) => {
                        let mut v = vault.lock().await;
                        v.check_rollback(resp.head_seq);
                        out.pushed += resp.results.len();
                        let reaction = v.push_answered(&resp.results, &resp.rejected);
                        v.save()?;
                        if !reaction.held.is_empty() {
                            out.quarantined += reaction.held.len();
                            warn_held(&v, &reaction.held, limits.max_update_bytes as usize);
                        }
                        if !reaction.purged.is_empty() {
                            tracing::warn!(vault = %id, "{} document(s) were permanently deleted elsewhere (unsent edits are kept as recovered notes)", reaction.purged.len());
                        }
                        if reaction.reload_keys {
                            not_sent(&mut v, pushes);
                            drop(v);
                            if rekeyed {
                                // Still refused with fresh keys: try again later.
                                break 'rounds;
                            }
                            // A note became individually shared (or its key
                            // rotated): fetch the new keys; the next round
                            // re-encrypts.
                            rekeyed = true;
                            self.refresh_keys(vault).await?;
                            continue 'rounds;
                        }
                    }
                    Err(e) if e.is_read_only() => {
                        not_sent(&mut *vault.lock().await, pushes);
                        out.read_only = true;
                        break 'rounds;
                    }
                    Err(e) if e.held().is_some() => {
                        not_sent(&mut *vault.lock().await, pushes);
                        out.held = e.held();
                        break 'rounds;
                    }
                    Err(e) if e.is_vault_full() => {
                        let mut v = vault.lock().await;
                        not_sent(&mut v, pushes);
                        v.full = true;
                        out.vault_full = true;
                        break 'rounds;
                    }
                    Err(e) if e.is_offline() => {
                        not_sent(&mut *vault.lock().await, pushes);
                        out.offline = true;
                        break 'rounds;
                    }
                    // Older servers refuse a whole batch for one bad update.
                    Err(e) if e.status() == Some(409) || e.status() == Some(413) => {
                        let mut v = vault.lock().await;
                        let reaction = v.push_refused(&ids, e.status() == Some(413));
                        not_sent(&mut v, pushes);
                        v.save()?;
                        if !reaction.held.is_empty() {
                            out.quarantined += reaction.held.len();
                            warn_held(&v, &reaction.held, limits.max_update_bytes as usize);
                        }
                        drop(v);
                        if e.status() == Some(409) {
                            let _ = self.catch_up(vault).await;
                        }
                        continue 'rounds;
                    }
                    Err(e) if e.status() == Some(412) && !rekeyed => {
                        not_sent(&mut *vault.lock().await, pushes);
                        rekeyed = true;
                        self.refresh_keys(vault).await?;
                        continue 'rounds;
                    }
                    Err(e) if e.status() == Some(403) => {
                        not_sent(&mut *vault.lock().await, pushes);
                        let _ = self.refresh_vault(vault).await;
                        out.remaining = vault.lock().await.replica.pending.len();
                        ui::warn(&format!(
                            "you no longer have write access to vault '{}'; {} local change(s) kept but not uploaded",
                            vault.lock().await.name(),
                            out.remaining
                        ));
                        return Ok(out);
                    }
                    Err(e) if e.status() == Some(404) => {
                        not_sent(&mut *vault.lock().await, pushes);
                        return Err(anyhow!(e)
                            .context("the vault no longer exists or you lost access to it"));
                    }
                    Err(e) => {
                        not_sent(&mut *vault.lock().await, pushes);
                        return Err(anyhow!(e).context("uploading changes"));
                    }
                }
            }
        }
        if !out.offline && !out.read_only && !out.vault_full && out.held.is_none() {
            let (carried, held) = self.carry(vault).await?;
            out.carried = carried;
            out.held = held;
        }
        out.remaining = vault.lock().await.replica.pending.len();
        Ok(out)
    }

    /// Updates set aside as too large go out in snapshots of their notes,
    /// which carry them to everyone (`notekpr_sync::carrier_now`).
    /// Returns how many notes went out, and whether the server holds changes
    /// back now.
    async fn carry(&self, vault: &SharedVault) -> Result<(usize, Option<crate::api::Held>)> {
        let (id, candidates) = {
            let v = vault.lock().await;
            (v.id().to_string(), v.outbox.carry_candidates())
        };
        if candidates.is_empty() {
            return Ok((0, None));
        }
        // A snapshot's `covers_seq` is our cursor: catch up first (protocol §6).
        match self.catch_up(vault).await {
            Ok(_) => {}
            Err(e) if e.is_offline() => return Ok((0, None)),
            Err(e) => return Err(anyhow!(e).context("catching up before a snapshot")),
        }
        let mut n = 0;
        for oid in candidates {
            let carrier = {
                let v = vault.lock().await;
                notekpr_sync::carrier_now(&v.replica, &v.outbox, &oid, false, &v.limits())
            };
            let Some(mut c) = carrier else { continue };
            members::sign_snapshot(&self.account, &id, &oid, &mut c.request);
            match self.api.create_snapshot(&id, &oid, &c.request).await {
                Ok(_) => {
                    let mut v = vault.lock().await;
                    v.carried(&oid, &c.held);
                    v.save()?;
                    n += 1;
                }
                // Held back for a while: the rest waits too.
                Err(e) if e.held().is_some() => return Ok((n, e.held())),
                // Offline, or the server's snapshot cooldown: the next push.
                Err(e) if e.is_offline() || e.status() == Some(429) => {}
                Err(e) => {
                    return Err(anyhow!(e).context("uploading a note's changes in a snapshot"));
                }
            }
        }
        Ok((n, None))
    }

    /// Upload compacted snapshots for objects with many updates. `jitter`
    /// spreads concurrent clients so they rarely compact the same object.
    pub async fn compact(&self, vault: &SharedVault, jitter: Option<Duration>) -> Result<usize> {
        let (id, candidates) = {
            let v = vault.lock().await;
            if v.read_only.is_some() || v.full {
                return Ok(0);
            }
            (v.id().to_string(), v.replica.compaction_candidates())
        };
        let mut n = 0;
        for oid in candidates {
            if let Some(max) = jitter {
                tokio::time::sleep(random_duration(max)).await;
            }
            self.snapshot_object(&id, vault, &oid).await?;
            n += 1;
        }
        Ok(n)
    }

    /// Store the current state of one object as a snapshot (revision).
    pub async fn snapshot_object(&self, id: &str, vault: &SharedVault, oid: &str) -> Result<bool> {
        // `covers_seq` is our cursor, which REST acknowledgements do not move;
        // catching up first makes it current and guarantees every update of
        // the object up to it has been applied (protocol §6).
        match self.catch_up(vault).await {
            Ok(_) => {}
            Err(e) if e.is_offline() => return Ok(false),
            Err(e) => return Err(anyhow!(e).context("catching up before a snapshot")),
        }
        let action = {
            let v = vault.lock().await;
            match notekpr_sync::snapshot_action(&v.replica, &v.outbox, oid, false) {
                Some(SnapshotAction::Snapshot(mut req)) => {
                    members::sign_snapshot(&self.account, id, oid, &mut req);
                    SnapshotAction::Snapshot(req)
                }
                Some(SnapshotAction::AdoptKey { ring, mut update }) => {
                    members::sign_key_update(&self.account, id, oid, &mut update);
                    SnapshotAction::AdoptKey { ring, update }
                }
                None => return Ok(false),
            }
        };
        let res = match &action {
            SnapshotAction::Snapshot(req) => {
                self.api.create_snapshot(id, oid, req).await.map(|_| ())
            }
            // An older note moves to its own key, with this snapshot under it.
            SnapshotAction::AdoptKey { update, .. } => {
                self.api
                    .put::<_, ()>(&format!("/vaults/{id}/objects/{oid}/key"), update)
                    .await
            }
        };
        match res {
            Ok(()) => {
                let mut v = vault.lock().await;
                if let SnapshotAction::AdoptKey { ring, .. } = action {
                    v.set_note_keyring(oid, ring);
                }
                v.replica.snapshot_created(oid);
                v.mark_state_dirty();
                v.save()?;
                Ok(true)
            }
            // No room for history: next time it has room.
            Err(e) if e.is_vault_full() => {
                vault.lock().await.full = true;
                Ok(false)
            }
            Err(e) if e.is_offline() => Ok(false),
            // Someone else gave it a key, or changes arrived meanwhile: next time.
            Err(e)
                if matches!(action, SnapshotAction::AdoptKey { .. })
                    && matches!(e.status(), Some(409 | 412)) =>
            {
                self.refresh_keys(vault).await?;
                Ok(false)
            }
            Err(e) => Err(anyhow!(e).context("uploading a snapshot")),
        }
    }

    /// Pending + catch-up + compaction for one vault.
    pub async fn sync_vault(&self, vault: &SharedVault) -> Result<PushOutcome> {
        self.catch_up(vault).await?;
        let out = self.push(vault).await?;
        if !out.offline && !out.read_only && !out.vault_full {
            self.compact(vault, None).await?;
        }
        Ok(out)
    }

    /// Download (or read from cache) and decrypt an attachment.
    pub async fn attachment(&self, vault: &SharedVault, attachment_id: &str) -> Result<Vec<u8>> {
        let (id, cached) = {
            let v = vault.lock().await;
            (v.id().to_string(), v.cached_attachment(attachment_id)?)
        };
        if let Some(d) = cached {
            return Ok(d);
        }
        let ct = self
            .api
            .get_bytes(&format!("/vaults/{id}/attachments/{attachment_id}"))
            .await?;
        let v = vault.lock().await;
        let pt = v.replica.decrypt_attachment(attachment_id, &ct)?;
        if !v.is_detached() {
            v.store().save_blob(attachment_id, &ct)?;
        }
        Ok(pt)
    }

    // ------------------------------------------------------------ post-quantum keys (#77, #78)

    /// Whether to use post-quantum keys with this server: its `/info`
    /// lists our KEM. Once one of the person's apps saw it listed, a server
    /// that stops is refused (`notekpr_sync::pq::server_takes_kem`): an
    /// error here, so nothing is sealed with X25519 on its word.
    pub async fn pq(&self) -> Result<bool> {
        let listed = self
            .server_info()
            .await
            .map_err(|e| anyhow!(e).context("asking the server what it takes"))?
            .takes_kem();
        let (mut seen, was) = self.profiles.update(|p| {
            let seen = p.kem_seen || p.synced_trust.kem_seen;
            (seen, p.kem_seen)
        })?;
        let on = notekpr_sync::pq::server_takes_kem(&mut seen, listed).map_err(|e| {
            anyhow!(
                "SECURITY: {e}. Nothing is shared or renewed until it does again; tell your administrator"
            )
        })?;
        if seen && !was {
            self.profiles.update(|p| p.kem_seen = true)?;
        }
        Ok(on)
    }

    /// Whether to sign with both halves and put post-quantum keys into
    /// membership logs with this server (#79): its `/info` lists hybrid
    /// signatures. Once one of the person's apps saw them listed, a server
    /// that stops is refused (`notekpr_sync::pq::server_takes_hybrid`): an
    /// older one would store entries without their second half.
    pub async fn hybrid(&self) -> Result<bool> {
        // Our post-quantum keys are published only once it takes our KEM,
        // and an entry with them is taken only once they are.
        let kem = self.pq().await?;
        let listed = self
            .server_info()
            .await
            .map_err(|e| anyhow!(e).context("asking the server what it takes"))?
            .takes_hybrid();
        let (mut seen, was) = self.profiles.update(|p| {
            let seen = p.hybrid_seen || p.synced_trust.hybrid_seen;
            (seen, p.hybrid_seen)
        })?;
        let on = notekpr_sync::pq::server_takes_hybrid(&mut seen, listed).map_err(|e| {
            anyhow!(
                "SECURITY: {e}. Nothing is shared or changed in vaults until it does again; tell your \
                 administrator"
            )
        })?;
        if seen && !was {
            let now = notekpr_core::now_ms();
            self.profiles.update(|p| {
                p.hybrid_seen = true;
                p.hybrid_seen_at =
                    crate::prefs::earliest(p.hybrid_seen_at, p.synced_trust.hybrid_seen_at);
                if p.hybrid_seen_at == 0 {
                    p.hybrid_seen_at = now;
                }
            })?;
            if let Err(e) = self.share_pq_trust().await {
                tracing::warn!("could not save that in your settings: {e:#}");
            }
        }
        Ok(on && kem)
    }

    /// When one of the person's apps first saw the server take hybrid
    /// signatures (ms; `None`: none did yet).
    pub fn hybrid_seen_at(&self) -> Option<i64> {
        let at = self
            .profiles
            .update(|p| crate::prefs::earliest(p.hybrid_seen_at, p.synced_trust.hybrid_seen_at))
            .unwrap_or(0);
        (at > 0).then_some(at)
    }

    /// The KEM keys to seal keys to these people with
    /// (`notekpr_sync::pq::kem_keys`): `members` of `vault_id` (their keys
    /// in one request) and `others` (one each), with their account keys,
    /// already checked against their pins. Theirs are checked with those,
    /// and pinned; ours is added. Also whom nothing may be sealed to (their
    /// keys changed or went missing): leave them out, as for a changed
    /// account key. With a server that doesn't take KEM keys: none.
    pub async fn kem_keys(
        &self,
        vault_id: Option<&str>,
        log: Option<&MemberLog>,
        members: &[(String, AccountPublic)],
        others: &[(String, AccountPublic)],
    ) -> Result<(engine::KemKeys, Vec<(String, notekpr_sync::pq::Refusal)>)> {
        let checked = self.check_kem_keys(vault_id, log, members, others).await?;
        self.keep_kem_pins(&checked).await?;
        Ok((checked.kem, checked.refused))
    }

    /// [`Session::kem_keys`] without keeping the pins made: for when what
    /// they're for is still to be checked ([`Session::keep_kem_pins`] once
    /// it is). With the vault's membership log (`log`), keys are sealed to
    /// the post-quantum keys it has for someone, which the server must show
    /// too (#79, `notekpr_sync::pq::check_with_log`).
    pub async fn check_kem_keys(
        &self,
        vault_id: Option<&str>,
        log: Option<&MemberLog>,
        members: &[(String, AccountPublic)],
        others: &[(String, AccountPublic)],
    ) -> Result<KemCheck> {
        if !self.pq().await? {
            return Ok(KemCheck::default());
        }
        let mut shown: std::collections::BTreeMap<String, AccountPqKeys> = Default::default();
        if let Some(v) = vault_id.filter(|_| !members.is_empty()) {
            let all: Vec<AccountPqKeys> = self
                .api
                .get(&format!("/vaults/{v}/pq-keys"))
                .await
                .context("fetching the vault's members' post-quantum keys")?;
            shown.extend(all.into_iter().map(|k| (k.user_id.clone(), k)));
        }
        for (id, _) in others.iter().filter(|(id, _)| *id != self.user_id) {
            if let Some(k) = self.shown_pq_keys(id).await? {
                shown.insert(id.clone(), k);
            }
        }
        let people: Vec<&(String, AccountPublic)> = members
            .iter()
            .chain(others)
            .filter(|(id, _)| *id != self.user_id)
            .collect();
        let mut pins = self.pq_pins()?;
        let before = pins.clone();
        let (mut kem, refused) = notekpr_sync::pq::kem_keys(
            &mut pins,
            people.iter().map(|(id, a)| {
                let logged = log.and_then(|l| l.pq_of(id, a));
                (id.as_str(), a, shown.get(id), logged)
            }),
        );
        let new_pins = pins
            .into_iter()
            .filter(|(k, _)| !before.contains_key(k))
            .collect();
        kem.insert_own(&self.user_id, &self.account);
        for (id, why) in &refused {
            ui::warn(&format!(
                "NOT sharing keys with {id}: their post-quantum keys {} since they were pinned. The \
                 server may be trying to read what they're given; tell your administrator",
                match why {
                    notekpr_sync::pq::Refusal::Changed => "changed",
                    notekpr_sync::pq::Refusal::Missing => "are missing",
                    notekpr_sync::pq::Refusal::Invalid => "don't check out",
                }
            ));
        }
        Ok(KemCheck {
            kem,
            refused,
            new_pins,
        })
    }

    /// Keep the post-quantum pins a check made: in this profile, and in the
    /// person's synced settings, for their other apps (tried again with the
    /// daily check if that fails now).
    pub async fn keep_kem_pins(&self, checked: &KemCheck) -> Result<()> {
        if checked.new_pins.is_empty() {
            return Ok(());
        }
        self.profiles.update(|p| {
            for (k, v) in &checked.new_pins {
                p.pq_pins.entry(k.clone()).or_insert_with(|| v.clone());
            }
        })?;
        if let Err(e) = self.share_pq_trust().await {
            tracing::warn!("could not save the pins in your settings: {e:#}");
        }
        Ok(())
    }

    /// Put this app's post-quantum pins, and that the server took KEM
    /// keys, into the person's synced settings, where their other apps keep
    /// them too (`members::keep_known`; `kem_seen` never unset).
    async fn share_pq_trust(&self) -> Result<()> {
        let (pins, seen, hybrid, hybrid_at) = self.profiles.update(|p| {
            (
                p.pq_pins.clone(),
                p.kem_seen,
                p.hybrid_seen,
                p.hybrid_seen_at,
            )
        })?;
        let synced = self.profiles.update(|p| p.synced_trust.clone())?;
        // Ours over theirs: a pin replaced here (an account reset accepted)
        // replaces theirs too, as one added does.
        let mut merged = synced.pq_pins.clone();
        members::keep_known(&mut merged, &pins);
        if merged == synced.pq_pins
            && (!seen || synced.kem_seen)
            && (!hybrid || synced.hybrid_seen)
            && crate::prefs::earliest(hybrid_at, synced.hybrid_seen_at) == synced.hybrid_seen_at
        {
            return Ok(());
        }
        crate::prefs::update(self, |prefs| {
            let mut theirs: std::collections::BTreeMap<String, String> = prefs
                .get("pq_pins")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let before = theirs.clone();
            members::keep_known(&mut theirs, &pins);
            let mut changed = theirs != before;
            prefs.insert(
                "pq_pins".into(),
                serde_json::to_value(&theirs).unwrap_or_default(),
            );
            if seen && prefs.get("kem_seen").and_then(|v| v.as_bool()) != Some(true) {
                prefs.insert("kem_seen".into(), true.into());
                changed = true;
            }
            if hybrid && prefs.get("hybrid_seen").and_then(|v| v.as_bool()) != Some(true) {
                prefs.insert("hybrid_seen".into(), true.into());
                changed = true;
            }
            let theirs_at = prefs
                .get("hybrid_seen_at")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let at = crate::prefs::earliest(hybrid_at, theirs_at);
            if at != theirs_at {
                prefs.insert("hybrid_seen_at".into(), at.into());
                changed = true;
            }
            changed
        })
        .await
    }

    /// [`Session::kem_keys`] for people given as the server shows them.
    pub async fn kem_keys_for_users(
        &self,
        vault_id: Option<&str>,
        log: Option<&MemberLog>,
        members: &[PublicUser],
        others: &[PublicUser],
    ) -> Result<(engine::KemKeys, Vec<(String, notekpr_sync::pq::Refusal)>)> {
        let keyed = |users: &[PublicUser]| -> Vec<(String, AccountPublic)> {
            users
                .iter()
                .filter_map(|u| {
                    let k = u.account_key.as_ref()?;
                    (k.user_id == u.id).then(|| Some((u.id.clone(), k.verify().ok()?)))?
                })
                .collect()
        };
        self.kem_keys(vault_id, log, &keyed(members), &keyed(others))
            .await
    }

    /// Just ours: for a new vault.
    pub async fn own_kem_keys(&self) -> Result<engine::KemKeys> {
        let mut kem = engine::KemKeys::none();
        if self.pq().await? {
            kem.insert_own(&self.user_id, &self.account);
        }
        Ok(kem)
    }

    /// Someone's post-quantum keys as the server shows them (`None`: none,
    /// or not shown to us).
    async fn shown_pq_keys(&self, user_id: &str) -> Result<Option<AccountPqKeys>> {
        match self.api.get(&format!("/users/{user_id}/pq-keys")).await {
            Ok(k) => Ok(k),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(anyhow!(e).context("fetching post-quantum keys")),
        }
    }

    /// Everyone's pinned post-quantum keys: this app's own pins over what
    /// the person's other apps pinned (`members::keep_known`).
    fn pq_pins(&self) -> Result<std::collections::BTreeMap<String, String>> {
        self.profiles.update(|p| {
            let mut all = p.synced_trust.pq_pins.clone();
            members::keep_known(&mut all, &p.pq_pins);
            all
        })
    }

    /// Whether the server has this account's post-quantum keys: device
    /// approvals and recovery updates are then signed with both halves
    /// (#79, [`crate::account::server_has_pq_keys`]).
    pub async fn pq_published(&self) -> Result<bool> {
        crate::account::server_has_pq_keys(&self.api, &self.account, &self.user_id).await
    }

    /// Bring this account and this device up to post-quantum keys (#77,
    /// #78) once the server takes them; every step can be repeated, and is
    /// checked again at most once a day:
    ///
    /// 1. the account's KEM and ML-DSA keys, published once (derived from
    ///    the account secret: what the server shows for us must be them);
    /// 2. this device's KEM key: saved (and read back) before it's sent, so
    ///    a retry sends the same one; the account secret sealed to it;
    /// 3. everyone pinned already gets their post-quantum keys pinned too,
    ///    while their account keys can still be trusted to vouch for them.
    ///
    /// One's own boxes of vaults and notes are sealed again as they're
    /// opened ([`Session::verified_keys`], `note_shares`).
    pub async fn upgrade_pq(&self, with_device: bool) -> Result<()> {
        let _running = self.upgrading.lock().await;
        let day = 24 * 3600 * 1000;
        let now = notekpr_core::now_ms();
        if self.profiles.update(|p| p.pq_checked_at)? > now - day {
            return Ok(());
        }
        match self.pq().await {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(e) => {
                ui::warn(&format!("{e:#}"));
                return Ok(());
            }
        }
        self.publish_pq_keys().await?;
        if self.kind == PrincipalKind::Human && with_device {
            self.upgrade_device().await?;
        }
        self.pin_everyones_pq_keys().await?;
        self.share_pq_trust().await?;
        // Our own boxes in the vaults this device keeps (their keys checked
        // when they were set), and of the notes shared with us. One not
        // sealed again (a read-only server, say): checked again next time,
        // not tomorrow.
        let mut resealed = true;
        for id in self.local_vault_ids() {
            if let Ok(Some(v)) = self.load_local(&id)
                && let Err(e) = self.try_reseal_vault(&id, &v.replica.keyring).await
            {
                tracing::warn!(vault = %id, "could not seal your keys again: {e:#}");
                resealed = false;
            }
        }
        if self.kind == PrincipalKind::Human {
            resealed &= crate::note_shares::reseal_all(self).await;
        }
        if resealed {
            self.profiles.update(|p| p.pq_checked_at = now)?;
        }
        Ok(())
    }

    pub async fn publish_pq_keys(&self) -> Result<()> {
        let ours = self.account.pq_public();
        match self.shown_pq_keys(&self.user_id).await? {
            Some(k) => {
                let shown = k.verify(&self.account.public()).ok();
                if shown.as_ref() != Some(&ours) {
                    bail!(
                        "SECURITY: the server shows other post-quantum keys for your account than yours. It \
                         may have been tampered with; tell your administrator"
                    );
                }
            }
            None => self
                .api
                .put::<_, ()>(
                    "/me/pq-keys",
                    &engine::pq_keys(&self.account, &self.user_id),
                )
                .await
                .context("publishing your post-quantum keys")?,
        }
        Ok(())
    }

    /// This device's KEM key: made, saved and read back under the profile's
    /// lock (two processes of this profile never make two), then sent with
    /// the account secret sealed to it until the server has it.
    async fn upgrade_device(&self) -> Result<()> {
        let Some(device_id) = self
            .profile
            .device_id
            .clone()
            .filter(|_| !self.profile.device_pending)
        else {
            return Ok(());
        };
        let secrets = SecretStore::open(&self.data_dir())?;
        let user_id = self.user_id.clone();
        let device = self
            .profiles
            .update(|_| -> Result<notekpr_core::keys::DeviceKey> {
                let mut d = secrets
                    .load_device(&user_id, &device_id)?
                    .ok_or_else(|| anyhow!("this device's keys are missing"))?;
                if d.kem.is_none() {
                    d.kem = Some(notekpr_core::keys::DeviceKem::generate());
                    secrets.save_device(&user_id, &device_id, &d)?;
                    let back = secrets.load_device(&user_id, &device_id)?;
                    if back.as_ref().and_then(|b| b.kem_public()) != d.kem_public() {
                        bail!("this device's new key couldn't be saved");
                    }
                }
                Ok(d)
            })??;
        let devices: Vec<DeviceInfo> = self.api.get("/devices").await?;
        let ours = devices.iter().find(|d| d.id == device_id);
        match ours.and_then(|d| d.kem_public.as_deref()) {
            Some(k) if Some(k) == device.kem_public() => Ok(()),
            Some(_) => bail!(
                "SECURITY: the server has another post-quantum key for this device than the one it made. \
                 Nothing was changed; tell your administrator"
            ),
            None => {
                // Our post-quantum keys were published just before
                // (`upgrade_pq`): the approval has both halves (#79).
                let req = engine::upgrade_device(
                    &self.account,
                    &self.user_id,
                    &device_id,
                    &device,
                    true,
                )?;
                self.api
                    .put::<_, ()>(&format!("/devices/{device_id}/kem"), &req)
                    .await
                    .context("upgrading this device's keys")
            }
        }
    }

    /// Fetch and pin the post-quantum keys of everyone whose account key is
    /// pinned already (members of our vaults, people notes are shared with
    /// or from), vouched for by those pinned keys.
    async fn pin_everyones_pq_keys(&self) -> Result<()> {
        // This app's own pins: what `verify_user` checks account keys
        // against.
        let pinned: Vec<String> = self.profiles.update(|p| p.pins.keys().cloned().collect())?;
        let mut people = Vec::new();
        for id in pinned.into_iter().filter(|id| *id != self.user_id) {
            let user: PublicUser = match self.api.get(&format!("/users/{id}")).await {
                Ok(u) => u,
                Err(e) if e.is_not_found() => continue,
                Err(e) => return Err(anyhow!(e).context("fetching someone's keys")),
            };
            if let Ok(Some(vu)) = self.verify_user(&user)
                && vu.pin != PinStatus::Changed
                && let Some(key) = user.account_key.as_ref().and_then(|k| k.verify().ok())
            {
                people.push((id, key));
            }
        }
        self.kem_keys(None, None, &[], &people).await?;
        Ok(())
    }

    // ------------------------------------------------------------ trust

    /// Verify a user's account key signature and check it against the pinned
    /// fingerprint (trust on first use). `None` if they have no keys yet.
    pub fn verify_user(&self, user: &PublicUser) -> Result<Option<VerifiedUser>> {
        let Some(key) = &user.account_key else {
            return Ok(None);
        };
        if key.user_id != user.id {
            bail!("the server returned a key that belongs to a different user");
        }
        let public = key.verify().map_err(|e| {
            anyhow!(
                "the account key of {} failed verification: {e}",
                user.display_name
            )
        })?;
        let fingerprint = public.fingerprint();
        let pin = if user.id == self.user_id {
            if public == self.account.public() {
                PinStatus::Match
            } else {
                PinStatus::Changed
            }
        } else {
            self.profiles
                .update(|p| engine::check_pin(&mut p.pins, &user.id, &fingerprint))?
        };
        Ok(Some(VerifiedUser {
            user: user.clone(),
            fingerprint,
            pin,
        }))
    }

    /// Replace a pin after the user confirmed a changed key out of band.
    pub fn accept_pin(&self, user_id: &str, fingerprint: &str) -> Result<()> {
        self.profiles.update(|p| {
            p.pins.insert(user_id.to_string(), fingerprint.to_string());
        })
    }

    /// As owner, wrap the current vault key for members who do not have it
    /// yet (added before they set up encryption). Members whose key changed
    /// since it was pinned are skipped with a warning.
    pub async fn grant_missing_keys(&self, vault: &SharedVault) -> Result<Vec<String>> {
        let (id, ring) = {
            let v = vault.lock().await;
            if v.role() != Role::Owner || v.read_only.is_some() {
                return Ok(vec![]);
            }
            (v.id().to_string(), v.replica.keyring.clone())
        };
        let members = self.api.members(&id).await?;
        let mut ok = Vec::new();
        for m in members
            .iter()
            .filter(|m| !m.has_current_key && m.user.account_key.is_some())
        {
            match self.verify_user(&m.user) {
                Ok(Some(vu)) if vu.pin == PinStatus::Changed => ui::warn(&format!(
                    "NOT sharing keys with {}: their account key changed since it was pinned (now {}). \
                     Verify it with them, then run `notekpr vault share` again with --accept-new-key",
                    m.user.display_name, vu.fingerprint
                )),
                Ok(Some(vu)) => {
                    if vu.pin == PinStatus::New {
                        ui::status(&format!(
                            "pinned the key of {} ({})",
                            m.user.display_name, vu.fingerprint
                        ));
                    }
                    // Added before they had keys: pin them in the log first.
                    let pending = !vault
                        .lock()
                        .await
                        .log
                        .to_pin(std::slice::from_ref(m))
                        .is_empty();
                    if pending {
                        let key = m.user.account_key.as_ref().expect("filtered").verify()?;
                        self.pin_member_key(vault, &m.user.id, m.role.clone(), &key)
                            .await?;
                    }
                    if vault.lock().await.log.vouches_for(m) {
                        ok.push(m.clone());
                    } else {
                        ui::warn(&format!(
                            "NOT sharing keys with {}: the vault's membership log doesn't list them with this \
                             key and role. The server may be adding people you didn't; tell your administrator",
                            m.user.display_name
                        ));
                    }
                }
                Ok(None) => {}
                Err(e) => ui::warn(&format!("skipping {}: {e:#}", m.user.display_name)),
            }
        }
        let users: Vec<PublicUser> = ok.iter().map(|m| m.user.clone()).collect();
        let log = vault.lock().await.log.clone();
        let (kem, _) = self
            .kem_keys_for_users(Some(&id), Some(&log), &users, &[])
            .await?;
        let envelopes = engine::missing_grants(&ring, &ok, &kem);
        if envelopes.is_empty() {
            return Ok(vec![]);
        }
        let names: Vec<String> = envelopes
            .iter()
            .filter_map(|e| {
                ok.iter()
                    .find(|m| m.user.id == e.user_id)
                    .map(|m| m.user.display_name.clone())
            })
            .collect();
        self.api
            .post::<_, ()>(
                &format!("/vaults/{id}/keys/grant"),
                &GrantKeysRequest { envelopes },
            )
            .await?;
        Ok(names)
    }

    /// `users` whose account key still matches its pin (or who have none),
    /// and those whose key changed or doesn't verify: a new key is never
    /// wrapped to the latter — they are left out until it is verified.
    pub fn split_changed_keys(&self, users: Vec<PublicUser>) -> (Vec<PublicUser>, Vec<PublicUser>) {
        users.into_iter().partition(|u| {
            matches!(self.verify_user(u), Ok(None))
                || matches!(self.verify_user(u), Ok(Some(vu)) if vu.pin != PinStatus::Changed)
        })
    }

    /// Who gets a note's new key, of the people the server lists for it:
    /// those the log has it shared with (that role, that key) whose key
    /// still matches its pin. The others are left out on purpose: a key
    /// that changed, or someone the log doesn't have it shared with.
    pub fn note_recipients(
        &self,
        log: &MemberLog,
        note_id: &str,
        shares: Vec<ObjectShareInfo>,
    ) -> (Vec<PublicUser>, Vec<PublicUser>) {
        let (ok, out): (Vec<ObjectShareInfo>, Vec<ObjectShareInfo>) =
            shares.into_iter().partition(|s| {
                s.user.account_key.is_some()
                    && matches!(self.verify_user(&s.user), Ok(Some(vu)) if vu.pin != PinStatus::Changed)
                    && log.vouches_for_share(note_id, s)
            });
        (
            ok.into_iter().map(|s| s.user).collect(),
            out.into_iter().map(|s| s.user).collect(),
        )
    }

    /// Move the vault to a new key epoch for the current members, and every
    /// note's key with it (removed members knew those too). Members and
    /// recipients whose key no longer matches its pin (or the vault's log)
    /// are left out on purpose, and told how to give them access again.
    pub async fn rotate_keys(&self, vault: &SharedVault) -> Result<u32> {
        let id = vault.lock().await.id().to_string();
        for attempt in 0..2 {
            let r = self.prepare_rotation(vault, None).await?;
            match self
                .api
                .post::<_, ()>(&format!("/vaults/{id}/keys/rotate"), &r.req)
                .await
            {
                Ok(()) => return self.rotated(vault, r).await,
                // Membership or notes changed meanwhile, or someone else
                // rotated: retry once with fresh keys.
                Err(e) if e.status() == Some(409) && attempt == 0 => {}
                Err(e) => return Err(anyhow!(e).context("rotating the vault key")),
            }
        }
        bail!("could not rotate the vault key (membership keeps changing); try again")
    }

    /// Remove a member, with the vault's new key for everyone else in the
    /// same request: nothing is ever written under a key they know. Returns
    /// the new epoch.
    pub async fn remove_member(&self, vault: &SharedVault, user_id: &str) -> Result<u32> {
        let id = vault.lock().await.id().to_string();
        for attempt in 0..2 {
            let mut r = self.prepare_rotation(vault, Some(user_id)).await?;
            let req = RemoveMemberRequest {
                log_entry: r.removal.take(),
                rotation: Some(r.req.clone()),
            };
            match self
                .api
                .delete_with(&format!("/vaults/{id}/members/{user_id}"), &req)
                .await
            {
                Ok(()) => return self.rotated(vault, r).await,
                // Membership, notes or the log changed meanwhile: retry
                // once with fresh keys.
                Err(e) if e.status() == Some(409) && attempt == 0 => {}
                Err(e) => return Err(anyhow!(e).context("removing the member")),
            }
        }
        bail!("could not remove the member (the vault keeps changing); try again")
    }

    /// As owner, rotate the keys someone who no longer has access still
    /// knows (they left, their agent was deleted, a note was removed from
    /// their list): the server marks them, and this renews them.
    pub async fn renew_pending_keys(&self, vault: &SharedVault) -> Result<()> {
        let id = {
            let v = vault.lock().await;
            if v.role() != Role::Owner || v.read_only.is_some() {
                return Ok(());
            }
            v.id().to_string()
        };
        // Already on it (several events can ask at once).
        let Some(_on_it) = Renewing::start(&self.renewing, &id) else {
            return Ok(());
        };
        self.renew_pending(vault, &id).await
    }

    async fn renew_pending(&self, vault: &SharedVault, id: &str) -> Result<()> {
        for attempt in 0..2 {
            let info: VaultInfo = self.api.get(&format!("/vaults/{id}")).await?;
            if info.rotation_pending {
                // Every note's key moves on with the vault's.
                let r = self.prepare_rotation(vault, None).await?;
                match self
                    .api
                    .post::<_, ()>(&format!("/vaults/{id}/keys/rotate"), &r.req)
                    .await
                {
                    Ok(()) => {
                        self.rotated(vault, r).await?;
                        return Ok(());
                    }
                    // Changed meanwhile (perhaps another app of ours
                    // rotated): look again.
                    Err(e) if e.status() == Some(409) && attempt == 0 => continue,
                    Err(e) => return Err(anyhow!(e).context("rotating the vault key")),
                }
            }
            if !info.notes_rotation_pending.is_empty() {
                self.refresh_keys(vault).await?;
            }
            for note in &info.notes_rotation_pending {
                crate::note_shares::rotate_note_key(self, vault, id, note).await?;
            }
            return Ok(());
        }
        Ok(())
    }

    /// The vault's new key and every note's, for the members but `removing`
    /// (with the removal's log entry, signed before the new key's).
    async fn prepare_rotation(
        &self,
        vault: &SharedVault,
        removing: Option<&str>,
    ) -> Result<Rotation> {
        let id = vault.lock().await.id().to_string();
        // The rotation must cover exactly the notes the server has keys for.
        self.refresh_keys(vault).await?;
        self.reload_member_log(vault).await?;
        let members: Vec<MemberInfo> = self
            .api
            .members(&id)
            .await?
            .into_iter()
            .filter(|m| Some(m.user.id.as_str()) != removing)
            .collect();
        // The new key goes only to members the owner's log vouches for
        // and whose key still matches its pin; anyone else is left out on
        // purpose and gets it once verified.
        let (_, changed) =
            self.split_changed_keys(members.iter().map(|m| m.user.clone()).collect());
        let (mut members, mut left_out): (Vec<MemberInfo>, Vec<MemberInfo>) = {
            let v = vault.lock().await;
            members.into_iter().partition(|m| {
                m.user.account_key.is_none()
                    || (v.log.vouches_for(m) && !changed.iter().any(|u| u.id == m.user.id))
            })
        };
        let mut not_given: Vec<String> = left_out
            .iter()
            .map(|m| m.user.display_name.clone())
            .collect();
        let mut recipients_out = std::collections::HashMap::new();
        let (keyed, shared) = {
            let v = vault.lock().await;
            let keyed: Vec<String> = v
                .replica
                .doc_keys
                .keys()
                .filter(|o| !v.outbox.waits_for_key(o))
                .cloned()
                .collect();
            (keyed, v.replica.shared.clone())
        };
        let mut recipients = std::collections::HashMap::new();
        for oid in keyed.iter().filter(|o| shared.contains(*o)) {
            let shares: Vec<notekpr_core::protocol::ObjectShareInfo> = match self
                .api
                .get(&format!("/vaults/{id}/objects/{oid}/shares"))
                .await
            {
                Ok(s) => s,
                Err(e) if e.is_not_found() => vec![],
                Err(e) => {
                    return Err(anyhow!(e).context("listing a shared note's recipients"));
                }
            };
            let (users, changed) = {
                let v = vault.lock().await;
                self.note_recipients(&v.log, oid, shares)
            };
            not_given.extend(changed.iter().map(|u| u.display_name.clone()));
            recipients_out.insert(
                oid.clone(),
                changed.into_iter().map(|u| u.id).collect::<Vec<_>>(),
            );
            recipients.insert(oid.clone(), users);
        }
        // Their post-quantum keys (#77; the log's, #79): anyone refused
        // (keys changed or missing since pinned) is left out, as for a
        // changed account key.
        let log = vault.lock().await.log.clone();
        let member_users: Vec<PublicUser> = members.iter().map(|m| m.user.clone()).collect();
        let mut others: Vec<PublicUser> = recipients.values().flatten().cloned().collect();
        others.retain(|u| !member_users.iter().any(|m| m.id == u.id));
        let (kem, refused) = self
            .kem_keys_for_users(Some(&id), Some(&log), &member_users, &others)
            .await?;
        let refuses = |uid: &str| refused.iter().any(|(r, _)| r == uid);
        let (fine, out): (Vec<MemberInfo>, Vec<MemberInfo>) =
            members.into_iter().partition(|m| !refuses(&m.user.id));
        members = fine;
        not_given.extend(out.iter().map(|m| m.user.display_name.clone()));
        left_out.extend(out);
        for (oid, users) in recipients.iter_mut() {
            let (fine, out): (Vec<PublicUser>, Vec<PublicUser>) = std::mem::take(users)
                .into_iter()
                .partition(|u| !refuses(&u.id));
            *users = fine;
            not_given.extend(out.iter().map(|u| u.display_name.clone()));
            recipients_out
                .entry(oid.clone())
                .or_insert_with(Vec::new)
                .extend(out.into_iter().map(|u| u.id));
        }
        let v = vault.lock().await;
        let notes: Vec<_> = keyed
            .iter()
            .map(|oid| {
                let meta = v
                    .replica
                    .index
                    .get(oid)
                    .map(|e| engine::ObjectMeta::of(&e))
                    .unwrap_or_default();
                (
                    oid.clone(),
                    &v.replica.doc_keys[oid],
                    meta,
                    recipients.remove(oid).unwrap_or_default(),
                )
            })
            .collect();
        let mut ring = v.replica.keyring.clone();
        let (mut req, rings) =
            engine::rotate_with_notes(&mut ring, &members, &v.replica.meta, &notes, &kem)?;
        // Left out on purpose, so the server knows it's no oversight.
        req.without = left_out
            .iter()
            .filter(|m| m.user.account_key.is_some())
            .map(|m| m.user.id.clone())
            .collect();
        for o in &mut req.objects {
            o.update.without = recipients_out.remove(&o.object_id).unwrap_or_default();
        }
        self.log_sendable(&v.log).await?;
        let hybrid = self.hybrid().await?;
        for o in &mut req.objects {
            if let Some(next) = rings.get(&o.object_id) {
                members::sign_grants(
                    &self.account,
                    &id,
                    &o.object_id,
                    next,
                    &mut o.update.envelopes,
                    hybrid,
                );
            }
        }
        let now = notekpr_core::now_ms();
        let removal = removing.and_then(|u| {
            v.log.next(
                &self.account,
                &self.user_id,
                &id,
                LogBody::Remove {
                    user_id: u.to_string(),
                },
                now,
            )
        });
        req.log_entry = members::rotation(&id, &ring).and_then(|body| {
            v.log.next_after(
                &self.account,
                &self.user_id,
                &id,
                removal.as_ref(),
                body,
                now,
            )
        });
        Ok(Rotation {
            req,
            removal,
            ring,
            rings,
            not_given,
        })
    }

    /// The server took a rotation: keep its keys. Returns the new epoch.
    async fn rotated(&self, vault: &SharedVault, r: Rotation) -> Result<u32> {
        let mut v = vault.lock().await;
        v.set_keyring(r.ring);
        for (oid, next) in r.rings {
            v.set_note_keyring(&oid, next);
        }
        if let Err(e) = self.load_member_log(&mut v).await {
            ui::warn(&format!("{e:#}"));
        }
        // New notes' keys not registered yet were wrapped under the old
        // vault key.
        let waiting: Vec<String> = v
            .outbox
            .new_keys
            .iter()
            .map(|k| k.object_id.clone())
            .collect();
        for oid in waiting {
            v.key_refused(&oid);
        }
        v.save()?;
        if !r.not_given.is_empty() {
            ui::warn(&format!(
                "the new key of '{}' went to everyone except {}: their account key changed (or the \
                 owner never added them). Verify their fingerprint with them, then give them access \
                 again with `notekpr vault share` (or `share-note` for a single note) and \
                 --accept-new-key",
                v.name(),
                r.not_given.join(", ")
            ));
        }
        Ok(r.req.new_epoch)
    }
}

/// A vault's pending keys being renewed, until dropped.
struct Renewing<'a> {
    set: &'a std::sync::Mutex<std::collections::BTreeSet<String>>,
    id: String,
}

impl<'a> Renewing<'a> {
    fn start(
        set: &'a std::sync::Mutex<std::collections::BTreeSet<String>>,
        id: &str,
    ) -> Option<Self> {
        set.lock()
            .unwrap()
            .insert(id.to_string())
            .then(|| Renewing {
                set,
                id: id.to_string(),
            })
    }
}

impl Drop for Renewing<'_> {
    fn drop(&mut self) {
        self.set.lock().unwrap().remove(&self.id);
    }
}

/// A new vault key, prepared for the server (`Session::prepare_rotation`).
struct Rotation {
    req: RotateKeysRequest,
    /// The `Remove` entry signed before the new key's, when removing someone.
    removal: Option<LogEntry>,
    ring: VaultKeyring,
    rings: std::collections::HashMap<String, VaultKeyring>,
    not_given: Vec<String>,
}

/// Tell why changes were kept back: too large, or no room in the quick notes
/// or for more drawings.
fn warn_held(v: &crate::vault::Vault, held: &[notekpr_sync::Held], max: usize) {
    let no_room: Vec<&notekpr_sync::Held> = held
        .iter()
        .filter(|h| h.reason == notekpr_sync::HoldReason::NoRoom)
        .collect();
    let drawings = no_room
        .iter()
        .filter(|h| v.replica.object_kind(&h.object_id) == ObjectKind::Drawing)
        .count();
    let quick = no_room.len() - drawings;
    if quick > 0 {
        ui::warn(&format!(
            "{} {quick} new quick note(s) stay on this device until then.",
            notekpr_core::quick::full_message(v.note_limit)
        ));
    }
    if drawings > 0 {
        ui::warn(&format!(
            "vault '{}': {drawings} new drawing(s) stay on this device until there's room for them: \
             {}",
            v.name(),
            notekpr_core::drawings::full_message(v.drawing_limit)
        ));
    }
    let no_room = no_room.len();
    if held.len() > no_room {
        warn_too_large(v.name(), held.len() - no_room, max);
    }
}

fn warn_too_large(vault_name: &str, n: usize, max: usize) {
    ui::warn(&format!(
        "vault '{vault_name}': {n} change(s) are larger than the server accepts ({max} bytes per change); they \
         go out with a copy of the whole note instead. If even that is too large, they stay on this device — \
         ask the administrator to raise the update size limit. Other changes keep syncing"
    ));
}

/// Uniformly random duration in `[0, max)`.
pub fn random_duration(max: Duration) -> Duration {
    let r = u64::from_le_bytes(notekpr_core::crypto::random_bytes::<8>());
    let ms = max.as_millis().max(1) as u64;
    Duration::from_millis(r % ms)
}
