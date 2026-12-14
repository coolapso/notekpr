//! A signed-in, unlocked profile: API client + account secret + local key,
//! and the network half of vault synchronisation (REST catch-up, pushing
//! pending updates and attachments, compaction, key management, TOFU pins).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use notekpr_core::engine::{self, Applied, VaultMeta, VaultReplica};
use notekpr_core::keys::AccountSecret;
use notekpr_core::protocol::*;
use tokio::sync::Mutex;

use crate::api::{Api, ApiError, Credentials};
use crate::profile::{Dirs, Profile, ProfileStore, ServerLimits};
use crate::secrets::{LocalKey, SecretStore};
use crate::store::{VaultStore, valid_id};
use crate::ui;
use crate::vault::{Keys, Vault, merge_applied};

mod member_log;
mod pq;
mod push;

pub use pq::{KemCheck, VerifiedUser};
pub use push::PushOutcome;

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
}

/// Uniformly random duration in `[0, max)`.
pub fn random_duration(max: Duration) -> Duration {
    let r = u64::from_le_bytes(notekpr_core::crypto::random_bytes::<8>());
    let ms = max.as_millis().max(1) as u64;
    Duration::from_millis(r % ms)
}
