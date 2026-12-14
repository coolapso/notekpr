//! Sharing a vault: whose keys we trust, members and their roles, and
//! the vault's keys (rotating them, granting them to new members).

use super::*;

// ------------------------------------------------------------------ sharing

/// The fingerprint of someone's account key as the server shows them: one
/// for them and self-signed (`None` otherwise, as for no key).
pub fn fingerprint(user: &PublicUser) -> Option<String> {
    notekpr_sync::pq::shown_account_key(user).map(|p| p.fingerprint())
}

pub fn pin_status(user: &PublicUser) -> Option<PinStatus> {
    let fp = fingerprint(user)?;
    Some(step(|c| match c.prefs.pins.get(&user.id) {
        None => PinStatus::New,
        Some(p) if *p == fp => PinStatus::Match,
        Some(_) => PinStatus::Changed,
    }))
}

/// Explicitly accept a (changed) key after verifying it out of band, and
/// the post-quantum keys it vouches for (they reset their account).
pub async fn trust_key(user: &PublicUser) {
    if let Some(fp) = fingerprint(user) {
        step(|c| {
            c.prefs.pins.insert(user.id.clone(), fp);
            state::save_prefs(c);
        });
        if let Err(e) = state::pq::repin(user).await {
            util::warn(&format!("their post-quantum keys weren't pinned: {e}"));
        }
    }
}

/// Someone's account key against its pin (pinned if new). Without a key
/// (they haven't set up encryption yet) there is nothing to check; a key
/// that isn't theirs or doesn't verify is refused.
pub(super) fn check_trust(user: &PublicUser) -> Result<(), String> {
    let Some(fp) = fingerprint(user) else {
        return match user.account_key {
            None => Ok(()),
            Some(_) => Err(format!(
                "The encryption key the server shows for {} isn't theirs. Tell your administrator.",
                user.display_name
            )),
        };
    };
    step(
        |c| match engine::check_pin(&mut c.prefs.pins, &user.id, &fp) {
            PinStatus::Changed => Err(format!(
                "The encryption key of {} changed since you last shared with them. This can happen if they reset their account — or if someone is intercepting. Compare fingerprints with them before continuing.",
                user.display_name
            )),
            PinStatus::New => {
                state::save_prefs(c);
                Ok(())
            }
            PinStatus::Match => Ok(()),
        },
    )
}

pub async fn share(vault: &str, user: &PublicUser, role: Role) -> Result<(), String> {
    let mut envelope_kem = None;
    let envelope = if user.account_key.is_some() {
        check_trust(user)?;
        let kem = state::pq::kem_keys(Some(vault), &[], std::slice::from_ref(user)).await?;
        let env = step(|c| {
            c.replicas
                .get(vault)
                .map(|r| engine::share_envelope(&r.keyring, user, &kem.kem))
        });
        envelope_kem = Some(kem);
        match env {
            Some(Ok(e)) => Some(e),
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err("vault not loaded".into()),
        }
    } else {
        None
    };
    let pending = envelope.is_none();
    // The owner vouches for them, with their key pinned, in the vault's log.
    let key = match &user.account_key {
        Some(k) => Some(k.verify().map_err(|e| e.to_string())?),
        None => None,
    };
    let kem = match &envelope_kem {
        Some(k) => k.kem.clone(),
        None => engine::KemKeys::none(),
    };
    let member = step(|c| {
        let hybrid = state::pq::takes_hybrid(c)?;
        Ok::<_, String>(state::member_log(c, vault).listing(
            &user.id,
            role.clone(),
            key.as_ref(),
            &kem,
            hybrid,
        ))
    })?;
    api::post::<_, MemberInfo>(
        &format!("/vaults/{vault}/members"),
        &AddMemberRequest {
            user_id: user.id.clone(),
            role,
            key_envelope: envelope,
            log_entry: step(|c| state::log_entry(c, vault, LogBody::Add { member })),
            invitation_id: None,
        },
    )
    .await
    .map_err(|e| e.message)?;
    state::reload_log(vault).await;
    step(|c| c.users.insert(user.id.clone(), user.clone()));
    if pending {
        info(format!(
            "{} will get access after their first sign-in.",
            user.display_name
        ));
    } else {
        success(format!("Shared with {}.", user.display_name));
    }
    Ok(())
}

pub async fn set_role(vault: &str, user_id: &str, role: Role) {
    // Once the log has our post-quantum keys, we make owners only of
    // members it has keys for (#79): theirs are written down first.
    if role == Role::Owner {
        let lacks = || {
            step(|c| {
                state::member_log(c, vault).state.is_some_and(|s| {
                    s.pq(&c.user_id).is_some() && s.member(user_id).is_some_and(|m| m.pq.is_none())
                })
            })
        };
        if lacks() {
            if let Err(e) = state::write_pq_keys_now(vault).await {
                util::warn(&format!("post-quantum keys not written down: {e}"));
            }
            if lacks() {
                error(
                    "They need to open an up-to-date notekpr once before they can be made an owner: their post-quantum keys aren't there yet.",
                );
                return;
            }
        }
    }
    let body = match role {
        Role::Owner => LogBody::MakeOwner {
            user_id: user_id.to_string(),
        },
        _ => LogBody::Role {
            user_id: user_id.to_string(),
            role: role.clone(),
        },
    };
    for attempt in 0.. {
        let log_entry = step(|c| state::log_entry(c, vault, body.clone()));
        let req = UpdateMemberRequest {
            role: role.clone(),
            log_entry,
        };
        match api::patch::<_, ()>(&format!("/vaults/{vault}/members/{user_id}"), &req).await {
            // Someone else changed who is in it since we last looked.
            Err(e) if e.status == 409 && e.message.contains("changed meanwhile") && attempt < 3 => {
                state::reload_log(vault).await;
            }
            Err(e) => {
                error(e.message);
                break;
            }
            Ok(()) => break,
        }
    }
    state::reload_log(vault).await;
}

/// Remove a member, with the vault's new key for everyone else in the same
/// request, so they can't read anything written afterwards.
pub async fn remove_member(vault: &str, user_id: &str) {
    for attempt in 0..2 {
        let mut r = match prepare_rotation(vault, Some(user_id)).await {
            Ok(r) => r,
            Err(e) => {
                error(e);
                return;
            }
        };
        let req = RemoveMemberRequest {
            log_entry: r.removal.take(),
            rotation: Some(r.req.clone()),
        };
        match api::delete_with(&format!("/vaults/{vault}/members/{user_id}"), &req).await {
            Ok(()) => {
                rotated(vault, r).await;
                success("Member removed and vault key rotated.");
                return;
            }
            // Membership, notes or the log changed meanwhile: retry once.
            Err(e) if e.status == 409 && attempt == 0 => {}
            Err(e) => {
                error(e.message);
                return;
            }
        }
    }
    error("Could not remove the member: the vault keeps changing; please try again.");
}

pub async fn rotate_keys(vault: &str) -> bool {
    for attempt in 0..2 {
        let r = match prepare_rotation(vault, None).await {
            Ok(r) => r,
            Err(e) => {
                error(e);
                return false;
            }
        };
        match api::post::<_, ()>(&format!("/vaults/{vault}/keys/rotate"), &r.req).await {
            Ok(()) => {
                rotated(vault, r).await;
                return true;
            }
            // Membership or notes changed meanwhile: retry once with fresh keys.
            Err(e) if e.status == 409 && attempt == 0 => {}
            Err(e) => {
                error(format!("Key rotation failed: {e}"));
                return false;
            }
        }
    }
    error("Key rotation failed: the vault keeps changing; please try again.");
    false
}

/// Owner: rotate the keys someone who no longer has access still knows
/// (they left, their agent was deleted, a note was removed from their
/// list): the server marks them, and this renews them.
pub async fn renew_pending_keys(vault: &str) {
    // Already on it (several events can ask at once).
    if !step(|c| c.renewing_keys.insert(vault.to_string())) {
        return;
    }
    if let Err(e) = renew_pending(vault).await {
        error(format!(
            "Could not renew a key someone who left still knows ({e}); it is tried again next time."
        ));
    }
    step(|c| c.renewing_keys.remove(vault));
}

async fn renew_pending(vault: &str) -> Result<(), String> {
    for attempt in 0..2 {
        let info: VaultInfo = api::get(&format!("/vaults/{vault}"))
            .await
            .map_err(|e| e.message)?;
        if info.rotation_pending {
            // Every note's key moves on with the vault's.
            let r = prepare_rotation(vault, None).await?;
            match api::post::<_, ()>(&format!("/vaults/{vault}/keys/rotate"), &r.req).await {
                Ok(()) => {
                    rotated(vault, r).await;
                    return Ok(());
                }
                // Changed meanwhile (perhaps another app of ours rotated):
                // look again.
                Err(e) if e.status == 409 && attempt == 0 => continue,
                Err(e) => return Err(e.message),
            }
        }
        if !info.notes_rotation_pending.is_empty() {
            state::reload_vault_keys(vault.to_string()).await;
        }
        for note in &info.notes_rotation_pending {
            rotate_note_key(vault, note).await?;
        }
        return Ok(());
    }
    Ok(())
}

/// A new vault key, prepared for the server ([`prepare_rotation`]).
struct Rotation {
    req: RotateKeysRequest,
    /// The `Remove` entry signed before the new key's, when removing someone.
    removal: Option<LogEntry>,
    ring: notekpr_core::keys::VaultKeyring,
    rings: HashMap<String, notekpr_core::keys::VaultKeyring>,
    not_given: BTreeSet<String>,
}

/// The vault's new key and every note's, for the members but `removing`
/// (with the removal's log entry, signed before the new key's).
async fn prepare_rotation(vault: &str, removing: Option<&str>) -> Result<Rotation, String> {
    // Whom keys go to is decided against the vault's log and the pins as
    // they were: if they moved while the keys were sealed (the page runs
    // meanwhile), it's decided again.
    for _ in 0..3 {
        if let Some(r) = prepare_rotation_once(vault, removing).await? {
            return Ok(r);
        }
    }
    Err("The vault's members keep changing; please try again.".into())
}

/// [`prepare_rotation`]; `None` if the log or the pins moved meanwhile.
async fn prepare_rotation_once(
    vault: &str,
    removing: Option<&str>,
) -> Result<Option<Rotation>, String> {
    // The rotation must cover exactly the notes the server has keys for,
    // and goes only to whom the log as it is now vouches for.
    state::reload_vault_keys(vault.to_string()).await;
    state::fresh_log(vault).await?;
    let members: Vec<MemberInfo> = api::get::<Vec<MemberInfo>>(&format!("/vaults/{vault}/members"))
        .await
        .map_err(|e| e.message)?
        .into_iter()
        .filter(|m| Some(m.user.id.as_str()) != removing)
        .collect();
    // The new key goes only to members the owner's log vouches for and
    // whose key we still trust. Anyone else — a key that changed (they
    // reset their account, or someone swaps keys) or someone the owner
    // never added — is left out on purpose and gets it once verified.
    let distrusted: BTreeSet<String> = members
        .iter()
        .filter(|m| m.user.account_key.is_some() && check_trust(&m.user).is_err())
        .map(|m| m.user.id.clone())
        .collect();
    let (mut members, mut left_out, head) = step(|c| {
        let (fine, out): (Vec<MemberInfo>, Vec<MemberInfo>) = members.into_iter().partition(|m| {
            m.user.account_key.is_none()
                || (state::vouched(c, vault, m) && !distrusted.contains(&m.user.id))
        });
        (fine, out, c.member_logs.get(vault).and_then(|l| l.head()))
    });
    let mut not_given: BTreeSet<String> = left_out
        .iter()
        .map(|m| m.user.display_name.clone())
        .collect();
    // Removed members knew every note's key too: they all move on, and
    // shared notes' new keys go to their current recipients.
    let (keyed, shared) = step(|c| {
        let Some(r) = c.replicas.get(vault) else {
            return (vec![], BTreeSet::new());
        };
        let o = c.outboxes.get(vault);
        let keyed: Vec<String> = r
            .doc_keys
            .keys()
            .filter(|n| !o.is_some_and(|o| o.waits_for_key(n)))
            .cloned()
            .collect();
        (keyed, r.shared.clone())
    });
    let mut recipients: HashMap<String, Vec<PublicUser>> = HashMap::new();
    let mut recipients_out: HashMap<String, Vec<String>> = HashMap::new();
    for n in keyed.iter().filter(|n| shared.contains(*n)) {
        let shares: Vec<ObjectShareInfo> =
            match api::get::<Vec<ObjectShareInfo>>(&format!("/vaults/{vault}/objects/{n}/shares"))
                .await
            {
                Ok(s) => s,
                Err(e) if e.status == 404 => vec![],
                Err(e) => return Err(e.message),
            };
        // Only to whom the log has the note shared with (that role, that
        // key), and never to a key that changed since it was pinned: anyone
        // else is left out of the note's new key.
        let (users, changed) = note_recipients(vault, n, shares);
        not_given.extend(changed.iter().map(|u| u.display_name.clone()));
        recipients_out.insert(n.clone(), changed.into_iter().map(|u| u.id).collect());
        recipients.insert(n.clone(), users);
    }
    // Their post-quantum keys (#77): anyone refused (keys changed or
    // missing since pinned) is left out, as for a changed account key.
    let member_users: Vec<PublicUser> = members.iter().map(|m| m.user.clone()).collect();
    let mut others: Vec<PublicUser> = recipients.values().flatten().cloned().collect();
    others.retain(|u| !member_users.iter().any(|m| m.id == u.id));
    let kem = state::pq::kem_keys(Some(vault), &member_users, &others).await?;
    let (fine, out): (Vec<MemberInfo>, Vec<MemberInfo>) =
        members.into_iter().partition(|m| !kem.refuses(&m.user.id));
    members = fine;
    not_given.extend(out.iter().map(|m| m.user.display_name.clone()));
    left_out.extend(out);
    for (n, users) in recipients.iter_mut() {
        let (fine, out): (Vec<PublicUser>, Vec<PublicUser>) = std::mem::take(users)
            .into_iter()
            .partition(|u| !kem.refuses(&u.id));
        *users = fine;
        not_given.extend(out.iter().map(|u| u.display_name.clone()));
        recipients_out
            .entry(n.clone())
            .or_default()
            .extend(out.into_iter().map(|u| u.id));
    }
    // What to seal, out of the state: a box sealed to a KEM key takes a few
    // milliseconds in the browser, a big vault's rotation hundreds of them,
    // so the page gets its turn between batches.
    let who: Vec<String> = members
        .iter()
        .map(|m| m.user.id.clone())
        .chain(recipients.values().flatten().map(|u| u.id.clone()))
        .collect();
    let taken = step(|c| {
        let pinned = pins_of(c, &who);
        let r = c.replicas.get(vault)?;
        let notes: Vec<_> = keyed
            .iter()
            .filter_map(|n| {
                let meta = r.index.get(n).map(|e| ObjectMeta::of(&e));
                Some((
                    n.clone(),
                    r.doc_keys.get(n)?.clone(),
                    meta.unwrap_or_default(),
                    recipients.remove(n).unwrap_or_default(),
                ))
            })
            .collect();
        Some((r.keyring.clone(), r.meta.clone(), notes, pinned))
    });
    let Some((mut ring, meta, notes, pinned)) = taken else {
        return Err("This vault isn't loaded yet; please try again.".into());
    };
    // `engine::rotate_with_notes`, a few notes at a time.
    let mut since = util::now_ms();
    let mut req =
        engine::rotate(&mut ring, &members, &meta, &kem.kem).map_err(|e| e.to_string())?;
    let mut rings = HashMap::new();
    for (object_id, doc_ring, meta, users) in &notes {
        if util::now_ms() - since > 40 {
            util::sleep(0).await;
            since = util::now_ms();
        }
        let (next, update) =
            engine::rotate_object_key(&ring, doc_ring, object_id, meta, users, &kem.kem)
                .map_err(|e| e.to_string())?;
        req.objects.push(ObjectKeyChange {
            object_id: object_id.clone(),
            update,
        });
        rings.insert(object_id.clone(), next);
    }
    step(|c| {
        let r = c
            .replicas
            .get(vault)
            .ok_or("This vault isn't loaded yet; please try again.")?;
        if c.member_logs.get(vault).and_then(|l| l.head()) != head || pins_of(c, &who) != pinned {
            return Ok(None);
        }
        // Names and icons as they are now: they may have changed meanwhile.
        req.encrypted_meta = r.meta.encrypt(&ring).map_err(|e| e.to_string())?;
        for o in &mut req.objects {
            if let (Some(e), Some(next)) = (r.index.get(&o.object_id), rings.get(&o.object_id)) {
                o.update.encrypted_meta = ObjectMeta::of(&e)
                    .encrypt(next, &o.object_id)
                    .map_err(|e| e.to_string())?;
            }
        }
        let removal = removing.and_then(|u| {
            state::log_entry(
                c,
                vault,
                LogBody::Remove {
                    user_id: u.to_string(),
                },
            )
        });
        req.log_entry = notekpr_sync::members::rotation(vault, &ring)
            .and_then(|body| state::log_entry_after(c, vault, removal.as_ref(), body));
        // Left out on purpose, so the server knows it's no oversight.
        req.without = left_out
            .iter()
            .filter(|m| m.user.account_key.is_some())
            .map(|m| m.user.id.clone())
            .collect();
        for o in &mut req.objects {
            o.update.without = recipients_out.remove(&o.object_id).unwrap_or_default();
        }
        // Every note's new key for the people it is shared with — never
        // with Ed25519 alone to a server that stopped taking both halves.
        let hybrid = state::pq::takes_hybrid(c)?;
        if let Some(a) = &c.account {
            for o in &mut req.objects {
                if let Some(next) = rings.get(&o.object_id) {
                    notekpr_sync::members::sign_grants(
                        a,
                        vault,
                        &o.object_id,
                        next,
                        &mut o.update.envelopes,
                        hybrid,
                    );
                }
            }
        }
        Ok(Some(Rotation {
            req,
            removal,
            ring,
            rings,
            not_given,
        }))
    })
}

/// What `who`'s account keys and post-quantum keys are pinned to.
fn pins_of(c: &Core, who: &[String]) -> Vec<(Option<String>, Option<String>)> {
    who.iter()
        .map(|id| {
            (
                c.prefs.pins.get(id).cloned(),
                c.prefs.pq_pins.get(id).cloned(),
            )
        })
        .collect()
}

/// The server took a rotation: keep its keys.
async fn rotated(vault: &str, r: Rotation) {
    let Rotation {
        ring,
        rings,
        not_given,
        ..
    } = r;
    step(|c| {
        let Some(r) = c.replicas.get_mut(vault) else {
            return;
        };
        r.keyring = ring;
        r.doc_keys.extend(rings);
        // New notes' keys not registered yet were wrapped under
        // the old vault key: new ones replace them.
        if let Some(o) = c.outboxes.get_mut(vault) {
            let waiting: Vec<String> = o.new_keys.iter().map(|k| k.object_id.clone()).collect();
            for n in waiting {
                o.key_refused(r, &n);
            }
        }
        state::persist_new_keys(c, vault, &[]);
    });
    state::reload_log(vault).await;
    if !not_given.is_empty() {
        info(format!(
            "The new key went to everyone except {}: their encryption key changed (or the vault's owner never added them). Compare fingerprints with them, then press “I verified it” in People & sharing to give them access again.",
            not_given.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
}

/// Owner: give keys to members who were added before they had any.
pub async fn grant_missing_keys(vault: &str) {
    // Only to whom the log as it is now vouches for.
    if let Err(e) = state::fresh_log(vault).await {
        util::warn(&format!("not giving keys: {e}"));
        return;
    }
    let Ok(members) = api::get::<Vec<MemberInfo>>(&format!("/vaults/{vault}/members")).await else {
        return;
    };
    let trusted: Vec<MemberInfo> = members
        .into_iter()
        .filter(|m| m.user.account_key.is_none() || check_trust(&m.user).is_ok())
        .collect();
    // Added before they had keys, or their key changed and we verified the
    // new one since: pin their keys in the log first.
    let to_pin: Vec<MemberInfo> = step(|c| {
        let log = state::member_log(c, vault);
        let changed = trusted.iter().filter(|m| log.key_changed(m));
        log.to_pin(&trusted)
            .into_iter()
            .chain(changed)
            .filter(|m| !m.has_current_key)
            .cloned()
            .collect()
    });
    for m in &to_pin {
        let Some(key) = notekpr_sync::pq::shown_account_key(&m.user) else {
            continue;
        };
        if let Err(e) = state::pin_member_key(vault, &m.user, m.role.clone(), &key).await {
            util::warn(&format!("could not pin a member's key: {e}"));
        }
    }
    // Only members the owner's log vouches for get the vault key: to their
    // KEM keys (#77), none to anyone refused.
    let trusted: Vec<MemberInfo> = step(|c| {
        trusted
            .into_iter()
            .filter(|m| state::vouched(c, vault, m))
            .collect()
    });
    let users: Vec<PublicUser> = trusted
        .iter()
        .filter(|m| !m.has_current_key)
        .map(|m| m.user.clone())
        .collect();
    let kem = match state::pq::kem_keys(Some(vault), &users, &[]).await {
        Ok(k) => k,
        Err(e) => {
            util::warn(&format!("no keys given: {e}"));
            return;
        }
    };
    let env = step(|c| {
        c.replicas
            .get(vault)
            .map(|r| engine::missing_grants(&r.keyring, &trusted, &kem.kem))
    })
    .unwrap_or_default();
    if !env.is_empty()
        && api::post::<_, ()>(
            &format!("/vaults/{vault}/keys/grant"),
            &GrantKeysRequest { envelopes: env },
        )
        .await
        .is_ok()
    {
        info("Shared vault keys with new members.");
    }
    // People single notes are shared with who were left without a note's
    // current key (their key changed): once verified, sharing it again
    // gives it to them.
    let shared: Vec<String> = step(|c| {
        c.replicas
            .get(vault)
            .map(|r| r.shared.iter().cloned().collect())
            .unwrap_or_default()
    });
    for note in shared {
        let Ok(shares) =
            api::get::<Vec<ObjectShareInfo>>(&format!("/vaults/{vault}/objects/{note}/shares"))
                .await
        else {
            continue;
        };
        for s in shares {
            // Only to whom the log has it shared with, in the role it has
            // them in (their key may have changed and been verified since).
            let Some(role) =
                step(|c| state::member_log(c, vault).share_role(&note, &s.user.id, &s.role))
            else {
                continue;
            };
            if !s.has_current_key
                && s.user.account_key.is_some()
                && check_trust(&s.user).is_ok()
                && let Err(e) = share_note(vault, &note, &s.user, role, false).await
            {
                util::warn(&format!("could not give a note's key again: {e}"));
            }
        }
    }
}
