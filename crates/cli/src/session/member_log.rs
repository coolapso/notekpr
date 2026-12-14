//! A vault's membership log, grants of note keys, and key rotation.

use anyhow::{Result, anyhow, bail};
use notekpr_core::engine::{self, Applied, PinStatus};
use notekpr_core::keys::{AccountPublic, VaultKeyring};
use notekpr_core::memberlog::{self, KeyCheckError, LogBody, LogEntry, LogError};
use notekpr_core::protocol::*;
use notekpr_sync::members::{self, MemberLog};

use crate::ui;
use crate::vault::Vault;

use super::{Session, SharedVault};

impl Session {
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
    pub(super) async fn verify_member_log(&self, v: &mut Vault, ring: &VaultKeyring) -> Result<()> {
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

    /// Owner: sign `body` into the vault's log (`POST /vaults/{v}/log`).
    pub(super) async fn append_log(&self, v: &mut Vault, body: LogBody) -> Result<()> {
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
    pub(super) async fn sign_missing_grants(&self, v: &mut Vault) -> Result<()> {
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
