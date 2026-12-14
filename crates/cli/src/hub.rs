//! The runtime shared by every front end: the set of open vaults of one
//! session, change notifications, and pushing local edits.
//!
//! One-shot CLI commands use a hub for a single catch-up + edit + push. The
//! sync daemon and gateway keep one alive, with
//! [`crate::livesync`] streaming remote changes into it over the WebSocket.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use anyhow::{Result, anyhow, bail};
use notekpr_core::doc::Picture;
use notekpr_core::engine::Applied;
use notekpr_core::protocol::{
    INDEX_OBJECT_ID, Limit, PrincipalKind, ReadOnly, Role, VaultInfo, VaultKind,
};
use notekpr_core::quick;
use serde::Serialize;
use tokio::sync::{Mutex, broadcast};

use crate::api::ApiError;
use crate::profile::ServerLimits;
use crate::session::{PushOutcome, Session, SharedVault};
use crate::ui;
use crate::vault::Vault;

#[derive(Clone, Debug)]
pub enum HubEvent {
    /// Documents or the index changed (`local` = made on this machine).
    Changed {
        vault_id: String,
        objects: Vec<String>,
        index_changed: bool,
        purged: Vec<String>,
        local: bool,
    },
    /// A vault became available (opened) on this hub.
    VaultAdded { vault_id: String },
    /// Access was revoked or the vault was deleted; the local copy is read-only.
    VaultClosed { vault_id: String, reason: String },
    /// Live connection state changed.
    Connection { online: bool },
    /// The server started or stopped refusing changes (local ones are kept
    /// and sent when it accepts them again).
    ServerMode { read_only: Option<ReadOnly> },
}

#[derive(Clone, Debug, Default)]
pub struct HubOptions {
    /// Restrict to these vaults (ids or unique names). Empty = all.
    pub vaults: Vec<String>,
    /// Refuse every write (gateway `--read-only`).
    pub read_only: bool,
    /// Fall back to the local replicas when the server is unreachable.
    pub offline_ok: bool,
    /// Catch up over REST and push pending changes while starting.
    pub catch_up: bool,
    /// Another process owns this profile's local data (a running sync
    /// daemon): only read the local copies — no network sync, no writes.
    pub detached: bool,
    /// Open the person's quick notes as well, whatever `vaults` says; with
    /// `vaults` empty, only them.
    pub quick_notes: bool,
    /// The device is another app's too (the desktop app's window, which
    /// handed it to its Markdown folder): that app gives it its KEM key
    /// (#77) and hands it over; this one never makes one for it.
    pub shared_device: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct VaultSummary {
    pub id: String,
    pub name: String,
    /// Its icon (an emoji), if it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// It has a picture, shown instead of its icon.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub picture: bool,
    pub role: Role,
    pub archived: bool,
    /// `quick_notes` for the person's quick notes (absent for vaults).
    #[serde(skip_serializing_if = "VaultKind::is_regular")]
    pub kind: VaultKind,
    /// For quick notes: how many they may hold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note_limit: Option<Limit>,
    /// Drawings in it (the trash's too), and how many it may hold.
    pub drawings: u64,
    pub drawing_limit: Limit,
    /// What its content takes on the server (bytes) and may take (MiB),
    /// as the server last said.
    pub storage_bytes: u64,
    pub storage_limit_mb: Limit,
    /// It is full: local changes wait here until it has room.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub full: bool,
    pub documents: usize,
    pub pending_changes: usize,
    /// Local changes too large for the server: kept here, not uploaded.
    #[serde(skip_serializing_if = "is_zero")]
    pub too_large_changes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<String>,
    pub seq: i64,
    pub last_sync: Option<i64>,
}

pub struct Hub {
    pub session: Arc<Session>,
    vaults: RwLock<BTreeMap<String, SharedVault>>,
    /// Allow-list as given by the user (ids or names).
    allow: Vec<String>,
    /// The quick notes are admitted whatever the allow-list says, and with
    /// it empty only they are.
    with_quick_notes: bool,
    /// Ids admitted by the allow-list (None = no restriction).
    allowed: RwLock<Option<BTreeSet<String>>>,
    pub read_only: bool,
    events: broadcast::Sender<HubEvent>,
    push_locks: std::sync::Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    online: AtomicBool,
    /// Whether the server refuses changes, as the live connection last said.
    server_read_only: std::sync::Mutex<Option<ReadOnly>>,
    /// The server holds this person's changes back (their daily write
    /// allowance is used up, or the account is suspended): nothing is pushed
    /// before it's time to try again, then; until when the server said; and
    /// whether suspended.
    held_until: std::sync::Mutex<Option<(std::time::Instant, std::time::Instant, bool)>>,
    /// A new hold, not said yet ([`Hub::take_held_news`]).
    held_news: std::sync::Mutex<Option<crate::api::Held>>,
    /// Whether "the server's storage is full" was said (once for all its
    /// vaults).
    pub(crate) server_full: AtomicBool,
    /// When true, local edits are pushed immediately (no live loop, or connected).
    push_now: AtomicBool,
    /// Notes edited on this machine and when, for "editing session ended"
    /// revisions (see [`Hub::snapshot_idle`]).
    edited: std::sync::Mutex<BTreeMap<(String, String), std::time::Instant>>,
    waiting_for_keys: RwLock<BTreeSet<String>>,
    /// One `open_listed` at a time: two at once (the live connection and a
    /// command, say) would both open a new vault, and the second copy would
    /// replace the first along with what was written into it meanwhile.
    opening: Mutex<()>,
    /// The public links this person made, kept current
    /// (docs/protocol.md §5.7).
    pub public: crate::public::Keeper,
    /// A live connection runs ([`livesync`](crate::livesync)): it keeps the
    /// public copies current as changes come; otherwise a command does
    /// before it ends ([`Hub::settle_public`]).
    live: AtomicBool,
    /// Vaults a command changed, whose public copies it checks at its end.
    public_dirty: std::sync::Mutex<BTreeSet<String>>,
    /// [`HubOptions::shared_device`].
    shared_device: bool,
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

impl Hub {
    pub async fn start(session: Arc<Session>, opts: HubOptions) -> Result<Arc<Hub>> {
        let (events, _) = broadcast::channel(1024);
        let hub = Arc::new(Hub {
            session,
            vaults: RwLock::new(BTreeMap::new()),
            allow: opts.vaults.clone(),
            with_quick_notes: opts.quick_notes,
            allowed: RwLock::new(None),
            read_only: opts.read_only || opts.detached,
            events,
            push_locks: Default::default(),
            online: AtomicBool::new(false),
            server_read_only: std::sync::Mutex::new(None),
            held_until: std::sync::Mutex::new(None),
            held_news: std::sync::Mutex::new(None),
            server_full: AtomicBool::new(false),
            push_now: AtomicBool::new(true),
            waiting_for_keys: Default::default(),
            edited: Default::default(),
            opening: Mutex::new(()),
            public: Default::default(),
            live: AtomicBool::new(false),
            public_dirty: Default::default(),
            shared_device: opts.shared_device,
        });
        hub.load(&opts).await?;
        if !opts.detached && hub.is_online() {
            hub.upgrade_pq().await;
        }
        if opts.catch_up && hub.is_online() {
            for v in hub.vault_ids() {
                if let Err(e) = hub.sync_vault(&v).await {
                    ui::warn(&format!("syncing vault {v}: {e:#}"));
                }
            }
        }
        Ok(hub)
    }

    async fn load(&self, opts: &HubOptions) -> Result<()> {
        if opts.detached {
            for id in self.session.local_vault_ids() {
                match self.session.load_local(&id) {
                    Ok(Some(mut v)) => {
                        v.detach();
                        self.vaults
                            .write()
                            .unwrap()
                            .insert(id, Arc::new(Mutex::new(v)));
                    }
                    Ok(None) => {}
                    Err(e) => ui::warn(&format!("{e:#}")),
                }
            }
            return self.apply_allow_list();
        }
        match self.session.api.vaults().await {
            Ok(list) => {
                self.set_online(true);
                // Learn (and remember) the size limits while online.
                let _ = self.limits().await;
                self.preresolve_allow_list(&list);
                self.open_listed(&list).await?;
                // Quick notes are there from the start (the Markdown folder
                // shows them), once per person.
                if (!self.restricted() || self.with_quick_notes)
                    && !self.read_only
                    && !list
                        .iter()
                        .any(|v| v.is_own_quick_notes(&self.session.user_id))
                    && let Err(e) = self.ensure_quick_notes().await
                {
                    tracing::debug!("quick notes not set up yet: {e:#}");
                }
            }
            Err(e)
                if (e.is_offline() || e.is_unauthorized() || matches!(e, ApiError::Auth(_)))
                    && opts.offline_ok =>
            {
                if e.is_network() {
                    ui::warn("the server is unreachable; working offline with the local copies");
                } else if e.is_offline() {
                    ui::warn(&format!(
                        "the server is not available right now ({e}); working offline with the local copies"
                    ));
                } else {
                    ui::warn(&format!(
                        "{e}; showing local copies only (run `notekpr login`)"
                    ));
                }
                for id in self.session.local_vault_ids() {
                    match self.session.load_local(&id) {
                        Ok(Some(v)) => {
                            self.vaults
                                .write()
                                .unwrap()
                                .insert(id, Arc::new(Mutex::new(v)));
                        }
                        Ok(None) => {}
                        Err(e) => ui::warn(&format!("{e:#}")),
                    }
                }
            }
            Err(e) => return Err(anyhow!(e).context("listing vaults")),
        }
        self.apply_allow_list()
    }

    /// Open every listed vault not open yet; vaults that disappeared from the
    /// list become read-only local copies. Returns newly opened ids.
    pub async fn open_listed(&self, list: &[VaultInfo]) -> Result<Vec<String>> {
        let _one_at_a_time = self.opening.lock().await;
        let mut added = Vec::new();
        let listed: BTreeSet<&str> = list.iter().map(|i| i.id.as_str()).collect();
        for info in list {
            if !self.id_may_be_allowed(&info.id) {
                continue;
            }
            if let Some(existing) = self.get(&info.id) {
                let mut v = existing.lock().await;
                if let Err(e) = self.session.apply_info(&mut v, info).await {
                    tracing::warn!(vault = %info.id, "refreshing vault: {e:#}");
                }
                continue;
            }
            match self.session.open_vault(info).await {
                Ok(v) => {
                    self.waiting_for_keys.write().unwrap().remove(&info.id);
                    // Never over a copy that is open already (and maybe
                    // written to).
                    if let std::collections::btree_map::Entry::Vacant(e) =
                        self.vaults.write().unwrap().entry(info.id.clone())
                    {
                        e.insert(Arc::new(Mutex::new(v)));
                        added.push(info.id.clone());
                    }
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    if msg.contains("no key has been shared") {
                        if self
                            .waiting_for_keys
                            .write()
                            .unwrap()
                            .insert(info.id.clone())
                        {
                            ui::status(&format!(
                                "vault {} was shared with you but its key has not arrived yet; it will open once the \
                                 owner's client grants it",
                                info.id
                            ));
                        }
                    } else {
                        ui::warn(&format!("cannot open vault {}: {msg}", info.id));
                    }
                }
            }
        }
        // Local replicas the server no longer lists: keep them read-only.
        for id in self.session.local_vault_ids() {
            if listed.contains(id.as_str()) || !self.id_may_be_allowed(&id) {
                continue;
            }
            let shared = match self.get(&id) {
                Some(s) => s,
                None => match self.session.load_local(&id) {
                    Ok(Some(v)) => {
                        let s = Arc::new(Mutex::new(v));
                        self.vaults.write().unwrap().insert(id.clone(), s.clone());
                        s
                    }
                    _ => continue,
                },
            };
            let mut v = shared.lock().await;
            if v.read_only.is_none() {
                v.read_only = Some(
                    "you no longer have access to this vault (local copy kept read-only)".into(),
                );
                v.mark_state_dirty();
                let _ = v.save();
            }
        }
        for id in &added {
            self.emit(HubEvent::VaultAdded {
                vault_id: id.clone(),
            });
        }
        Ok(added)
    }

    /// Whether only some vaults are open.
    fn restricted(&self) -> bool {
        !self.allow.is_empty() || self.with_quick_notes
    }

    /// Whether the person's Personal storage (their quick notes, and saved
    /// shapes) is theirs to use here: a person's, not limited to some
    /// vaults without it (`--vault "Quick notes"` keeps it). Agents have
    /// none.
    pub async fn has_personal_storage(&self) -> bool {
        self.session.kind != PrincipalKind::Agent
            && (!self.restricted() || self.with_quick_notes || self.quick_notes().await.is_some())
    }

    /// Resolve the allow-list from vault ids and the names cached in local
    /// replicas, so a command about one vault does not open all of them. Falls
    /// back to opening everything (names need decryption) when unsure.
    fn preresolve_allow_list(&self, list: &[VaultInfo]) {
        if !self.restricted() {
            return;
        }
        let names: Vec<(String, Option<String>)> = list
            .iter()
            .map(|i| {
                let name = self
                    .session
                    .vault_store(&i.id)
                    .ok()
                    .and_then(|s| s.load_state().ok().flatten())
                    .map(|s| s.meta.name);
                (i.id.clone(), name)
            })
            .collect();
        let mut ids = BTreeSet::new();
        for r in &self.allow {
            if names.iter().any(|(id, _)| id == r) {
                ids.insert(r.clone());
                continue;
            }
            // The name is the quick notes', whatever else may be called so.
            let reserved = quick::is_reserved_name(r);
            let matching: Vec<&String> = names
                .iter()
                .zip(list)
                .filter(|((_, n), i)| {
                    i.is_own_quick_notes(&self.session.user_id) == reserved
                        && (reserved || n.as_deref().is_some_and(|n| lower(n) == lower(r)))
                })
                .map(|((id, _), _)| id)
                .collect();
            let unknown = !reserved && names.iter().any(|(_, n)| n.is_none());
            match matching.as_slice() {
                [one] if !unknown => {
                    ids.insert((*one).clone());
                }
                _ => return,
            }
        }
        if self.with_quick_notes {
            ids.extend(
                list.iter()
                    .filter(|i| i.is_own_quick_notes(&self.session.user_id))
                    .map(|i| i.id.clone()),
            );
        }
        *self.allowed.write().unwrap() = Some(ids);
    }

    fn id_may_be_allowed(&self, id: &str) -> bool {
        match &*self.allowed.read().unwrap() {
            Some(set) => set.contains(id),
            None => true,
        }
    }

    /// Resolve the allow-list (names need decrypted metadata) and close every
    /// vault it does not admit.
    fn apply_allow_list(&self) -> Result<()> {
        if !self.restricted() {
            return Ok(());
        }
        let mut ids = BTreeSet::new();
        // (id, name, quick notes?)
        let open: Vec<(String, String, bool)> = self
            .vaults
            .read()
            .unwrap()
            .iter()
            .map(|(id, v)| {
                let (name, quick) = v
                    .try_lock()
                    .map(|g| (g.name().to_string(), g.is_quick_notes()))
                    .unwrap_or_default();
                (id.clone(), name, quick)
            })
            .collect();
        for r in &self.allow {
            let by_id = open.iter().find(|(id, _, _)| id == r);
            // The name is the quick notes', whatever else may be called so.
            let reserved = quick::is_reserved_name(r);
            let by_name: Vec<&(String, String, bool)> = open
                .iter()
                .filter(|(_, n, q)| *q == reserved && (reserved || lower(n) == lower(r)))
                .collect();
            match (by_id, by_name.as_slice()) {
                (Some((id, _, _)), _) => {
                    ids.insert(id.clone());
                }
                (None, [one]) => {
                    ids.insert(one.0.clone());
                }
                (None, []) => bail!("no vault '{r}' is accessible to this profile"),
                (None, _) => bail!("vault name '{r}' is ambiguous; use the vault id"),
            }
        }
        if self.with_quick_notes {
            for (id, v) in self.vaults.read().unwrap().iter() {
                if v.try_lock().is_ok_and(|g| g.is_quick_notes()) {
                    ids.insert(id.clone());
                }
            }
        }
        self.vaults
            .write()
            .unwrap()
            .retain(|id, _| ids.contains(id));
        *self.allowed.write().unwrap() = Some(ids);
        Ok(())
    }

    /// Post-quantum keys (#77, #78), once the server takes them: checked
    /// through once a day; a warning if it fails. Also on every connect of
    /// the live connection, and when the server accepts changes again.
    pub async fn upgrade_pq(&self) {
        if let Err(e) = self.session.upgrade_pq(!self.shared_device).await {
            ui::warn(&format!("{e:#}"));
        }
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    /// The server's size limits: fetched once while online, otherwise the
    /// remembered ones (never "unlimited"). Call it before taking a vault lock.
    pub async fn limits(&self) -> ServerLimits {
        if self.is_online()
            && let Err(e) = self.session.server_info().await
        {
            tracing::debug!("server info: {e}");
        }
        self.session.limits()
    }

    pub fn set_online(&self, online: bool) {
        if self.online.swap(online, Ordering::Relaxed) != online {
            self.emit(HubEvent::Connection { online });
        }
    }

    /// Whether the server refuses changes right now (as the live connection
    /// last said; one-off commands find out when a push is refused).
    pub fn server_read_only(&self) -> Option<ReadOnly> {
        *self.server_read_only.lock().unwrap()
    }

    /// Whether the server holds changes back until it's time to try again
    /// ([`Hub::hold`]), and how much longer it said.
    pub fn held(&self) -> Option<crate::api::Held> {
        let (retry, until, suspended) = (*self.held_until.lock().unwrap())?;
        let now = std::time::Instant::now();
        retry
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
            .map(|_| crate::api::Held {
                wait: until.saturating_duration_since(now),
                suspended,
            })
    }

    /// The server holds changes back: nothing is pushed until then (or
    /// [`crate::api::Held::retry_in`]). A hold that is news (none, or one
    /// that ended sooner, or for another reason) is said once
    /// ([`Hub::take_held_news`]).
    pub fn hold(&self, h: crate::api::Held) {
        let now = std::time::Instant::now();
        let retry = now + h.retry_in();
        let mut held = self.held_until.lock().unwrap();
        let news = held.is_none_or(|(t, _, suspended)| {
            suspended != h.suspended || t + std::time::Duration::from_secs(1) < retry
        });
        if news {
            *held = Some((retry, now + h.wait, h.suspended));
            *self.held_news.lock().unwrap() = Some(h);
        }
    }

    /// A new hold, once, as the server said it — even if it is over by now:
    /// to say it, and to push again when it ends.
    pub fn take_held_news(&self) -> Option<crate::api::Held> {
        self.held_news.lock().unwrap().take()
    }

    /// What the live connection says. Returns whether it changed.
    pub fn set_server_read_only(&self, read_only: Option<ReadOnly>) -> bool {
        let changed =
            std::mem::replace(&mut *self.server_read_only.lock().unwrap(), read_only) != read_only;
        if changed {
            self.emit(HubEvent::ServerMode { read_only });
        }
        changed
    }

    /// Whether local edits should be uploaded right away (false while the
    /// live loop is disconnected; it pushes after reconnecting).
    pub fn set_push_now(&self, v: bool) {
        self.push_now.store(v, Ordering::Relaxed);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events.subscribe()
    }

    pub fn emit(&self, ev: HubEvent) {
        let _ = self.events.send(ev);
    }

    pub fn emit_applied(&self, vault_id: &str, a: &Applied, local: bool) {
        if a.is_empty() {
            return;
        }
        let objects: Vec<String> = a.objects.iter().cloned().collect();
        self.public
            .changed(vault_id, &objects, a.index_changed || !a.purged.is_empty());
        self.emit(HubEvent::Changed {
            vault_id: vault_id.to_string(),
            objects: a.objects.iter().cloned().collect(),
            index_changed: a.index_changed,
            purged: a.purged.iter().cloned().collect(),
            local,
        });
    }

    /// A live connection runs from now on: it keeps public copies current.
    pub fn set_live(&self) {
        self.live.store(true, Ordering::Relaxed);
    }

    /// The end of a command: put up new copies of the public notes this
    /// person made in the vaults it changed, once its changes are sent.
    pub async fn settle_public(&self) {
        let dirty: Vec<String> = std::mem::take(&mut *self.public_dirty.lock().unwrap())
            .into_iter()
            .collect();
        for v in dirty {
            let sent = match self.get(&v) {
                Some(sv) => sv.lock().await.replica.pending.is_empty(),
                None => false,
            };
            if !sent || !self.is_online() {
                continue;
            }
            if let Err(e) = self.public.settle(self, &v).await {
                ui::warn(&format!("could not update a public note's page: {e:#}"));
            }
        }
    }

    pub fn vault_ids(&self) -> Vec<String> {
        self.vaults.read().unwrap().keys().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<SharedVault> {
        self.vaults.read().unwrap().get(id).cloned()
    }

    pub fn vaults(&self) -> Vec<SharedVault> {
        self.vaults.read().unwrap().values().cloned().collect()
    }

    /// Mark a vault read-only (access revoked, deleted).
    pub async fn close_vault(&self, id: &str, reason: &str) {
        if let Some(v) = self.get(id) {
            let mut g = v.lock().await;
            if g.read_only.is_none() {
                ui::warn(&format!(
                    "vault '{}': {reason}; the local copy is kept read-only",
                    g.name()
                ));
            }
            g.read_only = Some(reason.to_string());
            g.mark_state_dirty();
            let _ = g.save();
        }
        self.emit(HubEvent::VaultClosed {
            vault_id: id.to_string(),
            reason: reason.to_string(),
        });
    }

    /// Find an open vault by id or (unique, case-insensitive) name.
    pub async fn resolve(&self, reference: &str) -> Result<SharedVault> {
        if let Some(v) = self.get(reference) {
            return Ok(v);
        }
        // The name is the quick notes', whatever else may be called so.
        if quick::is_reserved_name(reference) {
            return self
                .quick_notes()
                .await
                .ok_or_else(|| anyhow!("there are no quick notes on this device yet"));
        }
        let mut matches = Vec::new();
        for v in self.vaults() {
            let (name, is_quick) = {
                let g = v.lock().await;
                (g.name().to_string(), g.is_quick_notes())
            };
            if is_quick {
                continue;
            }
            if name == reference {
                return Ok(v);
            }
            if lower(&name) == lower(reference) {
                matches.push(v);
            }
        }
        match matches.len() {
            1 => Ok(matches.remove(0)),
            0 => bail!("no vault '{reference}' (see `notekpr vault list`)"),
            _ => bail!("vault name '{reference}' is ambiguous; use the vault id"),
        }
    }

    /// The person's quick notes, if they are open here.
    pub async fn quick_notes(&self) -> Option<SharedVault> {
        for v in self.vaults() {
            if v.lock().await.is_quick_notes() {
                return Some(v);
            }
        }
        None
    }

    /// The person's quick notes, made the first time (online, people only).
    pub async fn ensure_quick_notes(&self) -> Result<SharedVault> {
        if let Some(v) = self.quick_notes().await {
            return Ok(v);
        }
        if self.session.kind == PrincipalKind::Agent {
            bail!("agents have no quick notes");
        }
        if self.read_only {
            bail!("this endpoint is read-only");
        }
        if !self.is_online() {
            bail!("quick notes are set up the first time this device is online");
        }
        if let Some(v) = crate::manage::create_quick_notes(&self.session).await? {
            let id = v.id().to_string();
            if let Some(set) = self.allowed.write().unwrap().as_mut() {
                set.insert(id.clone());
            }
            let shared = Arc::new(Mutex::new(v));
            self.vaults
                .write()
                .unwrap()
                .insert(id.clone(), shared.clone());
            self.emit(HubEvent::VaultAdded { vault_id: id });
            return Ok(shared);
        }
        // Another app made them meanwhile.
        let list = self.session.api.vaults().await?;
        if let Some(set) = self.allowed.write().unwrap().as_mut() {
            set.extend(
                list.iter()
                    .filter(|i| i.is_own_quick_notes(&self.session.user_id))
                    .map(|i| i.id.clone()),
            );
        }
        self.open_listed(&list).await?;
        self.quick_notes()
            .await
            .ok_or_else(|| anyhow!("your quick notes could not be opened"))
    }

    pub async fn summaries(&self) -> Vec<VaultSummary> {
        let mut out = Vec::new();
        for v in self.vaults() {
            out.push(summary(&*v.lock().await));
        }
        out.sort_by(|a, b| lower(&a.name).cmp(&lower(&b.name)).then(a.id.cmp(&b.id)));
        out
    }

    fn push_lock(&self, vault_id: &str) -> Arc<Mutex<()>> {
        self.push_locks
            .lock()
            .unwrap()
            .entry(vault_id.to_string())
            .or_default()
            .clone()
    }

    /// Upload a vault's pending changes (serialised per vault).
    pub async fn push(&self, vault_id: &str) -> Result<PushOutcome> {
        let Some(v) = self.get(vault_id) else {
            bail!("vault {vault_id} is not open")
        };
        let lock = self.push_lock(vault_id);
        let _g = lock.lock().await;
        // The live connection says when the server accepts changes again
        // (and the live loop pushes then).
        if self.server_read_only().is_some() {
            return Ok(PushOutcome {
                remaining: v.lock().await.replica.pending.len(),
                read_only: true,
                ..Default::default()
            });
        }
        // Not before the server said (the live loop pushes then).
        if let Some(held) = self.held() {
            return Ok(PushOutcome {
                remaining: v.lock().await.replica.pending.len(),
                held: Some(held),
                ..Default::default()
            });
        }
        let out = self.session.push(&v).await?;
        if out.offline {
            self.set_online(false);
        }
        if let Some(h) = out.held {
            self.hold(h);
        }
        Ok(out)
    }

    /// Catch up over REST, push and compact one vault.
    pub async fn sync_vault(&self, vault_id: &str) -> Result<PushOutcome> {
        let Some(v) = self.get(vault_id) else {
            bail!("vault {vault_id} is not open")
        };
        let applied = self.session.catch_up(&v).await?;
        self.emit_applied(vault_id, &applied, false);
        let mut rescued = v.lock().await.take_rescued();
        let out = self.push(vault_id).await?;
        // Notes kept from unsent edits of notes deleted elsewhere (also
        // refused pushes): uploaded by the push, shown like local edits.
        rescued.extend(v.lock().await.take_rescued());
        if !rescued.is_empty() {
            self.emit(HubEvent::Changed {
                vault_id: vault_id.to_string(),
                objects: rescued,
                index_changed: true,
                purged: vec![],
                local: true,
            });
        }
        if !out.offline && !out.read_only && !out.vault_full && out.held.is_none() {
            if let Err(e) = self.session.compact(&v, None).await {
                tracing::warn!("compaction failed: {e:#}");
            }
            if let Err(e) = self.session.grant_missing_keys(&v).await {
                tracing::warn!("granting keys failed: {e:#}");
            }
            if let Err(e) = self.session.renew_pending_keys(&v).await {
                ui::warn(&format!(
                    "could not renew a key someone who left still knows: {e:#}"
                ));
            }
        }
        Ok(out)
    }

    /// Call after a local edit was applied and saved: notifies listeners and
    /// uploads it unless the live loop is disconnected.
    pub async fn local_changed(
        &self,
        vault_id: &str,
        objects: Vec<String>,
        index_changed: bool,
    ) -> PushOutcome {
        {
            let now = std::time::Instant::now();
            let mut edited = self.edited.lock().unwrap();
            for o in objects.iter().filter(|o| o.as_str() != INDEX_OBJECT_ID) {
                edited.insert((vault_id.to_string(), o.clone()), now);
            }
        }
        self.public.changed(vault_id, &objects, index_changed);
        if !self.live.load(Ordering::Relaxed) {
            self.public_dirty
                .lock()
                .unwrap()
                .insert(vault_id.to_string());
        }
        self.emit(HubEvent::Changed {
            vault_id: vault_id.to_string(),
            objects,
            index_changed,
            purged: vec![],
            local: true,
        });
        if !self.push_now.load(Ordering::Relaxed) {
            let pending = match self.get(vault_id) {
                Some(v) => v.lock().await.replica.pending.len(),
                None => 0,
            };
            return PushOutcome {
                remaining: pending,
                offline: true,
                ..Default::default()
            };
        }
        match self.push(vault_id).await {
            Ok(o) => o,
            Err(e) => {
                ui::warn(&format!(
                    "upload failed (changes are kept and retried): {e:#}"
                ));
                PushOutcome {
                    offline: true,
                    ..Default::default()
                }
            }
        }
    }

    /// Store a revision (snapshot) of every note edited here that has been
    /// idle for `idle` and gathered at least `min_updates` updates since its
    /// last snapshot. This is what makes revision history useful between the
    /// much rarer compactions. Returns the number of revisions stored.
    pub async fn snapshot_idle(&self, idle: std::time::Duration, min_updates: u32) -> usize {
        let due: Vec<(String, String)> = {
            let edited = self.edited.lock().unwrap();
            edited
                .iter()
                .filter(|(_, t)| t.elapsed() >= idle)
                .map(|(k, _)| k.clone())
                .collect()
        };
        let mut n = 0;
        for key in due {
            let (vid, oid) = &key;
            let Some(v) = self.get(vid) else {
                self.edited.lock().unwrap().remove(&key);
                continue;
            };
            let (count, pending) = {
                let g = v.lock().await;
                (
                    g.replica.since_snapshot.get(oid).copied().unwrap_or(0),
                    g.replica.pending.iter().any(|p| &p.object_id == oid),
                )
            };
            if pending || !self.is_online() {
                continue;
            }
            self.edited.lock().unwrap().remove(&key);
            if count < min_updates || g_read_only(&v).await {
                continue;
            }
            match self.session.snapshot_object(vid, &v, oid).await {
                Ok(true) => n += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!("storing a revision failed: {e:#}"),
            }
        }
        n
    }

    /// Save every vault with unsaved changes.
    pub async fn save_all(&self) {
        for v in self.vaults() {
            if let Err(e) = v.lock().await.save() {
                ui::warn(&format!("saving the local copy failed: {e:#}"));
            }
        }
    }

    pub fn is_allowed(&self, id: &str) -> bool {
        self.id_may_be_allowed(id) && self.get(id).is_some()
    }

    pub fn waiting_for_keys(&self) -> Vec<String> {
        self.waiting_for_keys
            .read()
            .unwrap()
            .iter()
            .cloned()
            .collect()
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

async fn g_read_only(v: &SharedVault) -> bool {
    let g = v.lock().await;
    g.read_only.is_some() || g.full || !g.replica.can_write()
}

pub fn summary(v: &Vault) -> VaultSummary {
    VaultSummary {
        id: v.id().to_string(),
        name: v.name().to_string(),
        icon: v.replica.meta.icon.clone(),
        picture: v
            .replica
            .meta
            .picture
            .as_ref()
            .is_some_and(|p| p.fits(Picture::VAULT)),
        role: v.role(),
        archived: v.archived,
        kind: v.kind,
        note_limit: v.is_quick_notes().then_some(v.note_limit),
        drawings: v.drawing_count(),
        drawing_limit: v.drawing_limit,
        storage_bytes: v.storage_bytes,
        storage_limit_mb: v.storage_limit_mb,
        full: v.full || v.storage_limit_mb.reached_mb(v.storage_bytes),
        documents: v.notes().len(),
        pending_changes: v.replica.pending.len(),
        too_large_changes: v.outbox.held_count(),
        read_only: v.read_only.clone(),
        seq: v.replica.seq,
        last_sync: v.last_sync,
    }
}
