//! Pushing a vault's pending changes, carrying set-aside ones,
//! compaction and snapshots.

use std::time::Duration;

use anyhow::{Result, anyhow};
use notekpr_core::protocol::*;
use notekpr_sync::SnapshotAction;
use notekpr_sync::members;

use crate::ui;

use super::{Session, SharedVault, random_duration};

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

impl Session {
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
