//! Post-quantum keys (#77, #78, #79) and the pins of people's keys
//! (trust on first use).

use anyhow::{Context, Result, anyhow, bail};
use notekpr_core::engine::{self, PinStatus};
use notekpr_core::keys::{AccountPublic, VaultKeyring};
use notekpr_core::memberlog;
use notekpr_core::protocol::*;
use notekpr_sync::members::{self, MemberLog};

use crate::secrets::SecretStore;
use crate::ui;
use crate::vault::Vault;

use super::Session;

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

    /// The post-quantum keys a verified log gives people (#79), every pair
    /// it ever gave, against ours and our pins: other keys are refused like
    /// a changed key; whoever had no pin yet is pinned.
    pub(super) async fn check_log_pq(&self, log: &MemberLog, vault: &str) -> Result<()> {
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
    pub(super) async fn write_pq_keys(&self, v: &mut Vault) -> Result<()> {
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
}
