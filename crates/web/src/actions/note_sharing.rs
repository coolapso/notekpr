//! Sharing single notes: a note's own key, sharing and unsharing it,
//! roles, its comments, rotating its key, and leaving a note shared
//! with us.

use super::*;

// ------------------------------------------------------------------ sharing single notes

/// Share one note (not the vault) with someone. The note first gets its own
/// key; the person receives only that key.
/// Share a note with someone. `with_comments`: its comments written so far
/// go with it — to everyone it is shared with (docs/comments.md §5).
pub async fn share_note(
    vault: &str,
    note: &str,
    user: &PublicUser,
    role: Role,
    with_comments: bool,
) -> Result<(), String> {
    if user.account_key.is_none() {
        return Err(format!(
            "{} hasn't set up encryption yet. Ask them to sign in once, then share again.",
            user.display_name
        ));
    }
    check_trust(user)?;
    ensure_note_key(vault, note).await?;
    let kem = state::pq::kem_keys(Some(vault), &[], std::slice::from_ref(user)).await?;
    let hybrid = step(state::pq::takes_hybrid)?;
    let env = step(|c| {
        let ring = c.replicas.get(vault)?.doc_keys.get(note)?;
        let account = c.account.as_ref()?;
        // Signed by us, so they can tell the key is really ours.
        Some(
            engine::object_share_envelope(ring, note, user, &kem.kem).map(|env| {
                let mut env = [env];
                notekpr_sync::members::sign_grants(account, vault, note, ring, &mut env, hybrid);
                let [env] = env;
                env
            }),
        )
    });
    let envelope = match env {
        Some(Ok(e)) => e,
        Some(Err(e)) => return Err(e.to_string()),
        None => return Err("The note's key is not available.".into()),
    };
    let req = AddObjectShareRequest {
        user_id: user.id.clone(),
        log_entry: share_entry(vault, note, user, &role, &kem.kem),
        role: role.clone(),
        envelope,
        invitation_id: None,
    };
    match api::post::<_, ObjectShareInfo>(&format!("/vaults/{vault}/objects/{note}/shares"), &req)
        .await
    {
        Ok(_) => {}
        Err(e) if e.status == 409 && e.message.contains("already shared") => {
            api::patch::<_, ()>(
                &format!("/vaults/{vault}/objects/{note}/shares/{}", user.id),
                &UpdateMemberRequest {
                    log_entry: share_entry(vault, note, user, &role, &kem.kem),
                    role,
                },
            )
            .await
            .map_err(|e| e.message)?;
        }
        Err(e) if e.status == 409 && e.message.contains("through the vault") => {
            return Err(format!(
                "{} is a member of this vault and can already open the note.",
                user.display_name
            ));
        }
        // The key changed meanwhile (someone removed a person): reload and let the user retry.
        Err(e) if e.status == 412 => {
            state::reload_vault_keys(vault.to_string()).await;
            return Err("The note's key just changed. Please try again.".into());
        }
        Err(e) => return Err(e.message),
    }
    step(|c| {
        c.users.insert(user.id.clone(), user.clone());
        if let Some(r) = c.replicas.get_mut(vault) {
            r.shared.insert(note.to_string());
        }
    });
    state::reload_log(vault).await;
    if with_comments {
        carry_comments(vault, note).await;
    }
    let title = step(|c| {
        state::send_presence(c);
        c.note_title(vault, note).unwrap_or_default()
    });
    state::ui().tree_rev.update(|v| *v += 1);
    state::ui().shares_rev.update(|v| *v += 1);
    success(format!("Shared “{title}” with {}.", user.display_name));
    Ok(())
}

/// The comments written on a shared note so far go to everyone it is
/// shared with (docs/comments.md §5).
pub(crate) async fn carry_comments(vault: &str, note: &str) {
    // Where sharing started comes with the vault's keys.
    state::reload_vault_keys(vault.to_string()).await;
    step(|c| {
        let sent = c
            .replicas
            .get_mut(vault)
            .and_then(|r| r.carry_comments(note).ok())
            .is_some_and(|p| !p.is_empty());
        if sent {
            crate::cache::note_local(c, vault, &comments_object(note));
            state::schedule_flush(c);
        }
    });
}

/// Give a note its own document key (once), re-encrypting its current
/// content under it so people it is shared with can read it.
pub(super) async fn ensure_note_key(vault: &str, note: &str) -> Result<(), String> {
    for attempt in 0..3 {
        if step(|c| state::is_shared_note(c, vault, note)) {
            return Ok(());
        }
        // The new key's first snapshot must cover every stored change of the
        // note, including our own: send them and wait for the server.
        step(state::flush_now);
        for _ in 0..50 {
            if !step(|c| {
                c.replicas
                    .get(vault)
                    .is_some_and(|r| r.pending.iter().any(|p| p.object_id == note))
            }) {
                break;
            }
            util::sleep(100).await;
        }
        let made = step(|c| {
            let r = c.replicas.get(vault)?;
            let meta = r.index.get(note).map(|e| ObjectMeta::of(&e));
            let meta = meta.unwrap_or_default();
            let st = r.note(note).map(|n| n.encode_state()).unwrap_or_default();
            let waiting = c.outboxes.get(vault).is_some_and(|o| o.waits_for_key(note));
            let made = match r.doc_keys.get(note) {
                // Its own key already: a fresh one without a link to it, so
                // recipients never read what was written before.
                Some(doc) if !waiting => {
                    engine::start_sharing_keyed(&r.keyring, doc, note, &meta, &st, r.seq)
                }
                _ => engine::start_sharing(&r.keyring, note, &meta, &st, r.seq),
            };
            Some(made.map(|(ring, mut req)| {
                if let Some(a) = &c.account {
                    notekpr_sync::members::sign_key_update(a, vault, note, &mut req);
                }
                (ring, req)
            }))
        });
        let (ring, req) = match made {
            Some(Ok(x)) => x,
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err("vault not loaded".into()),
        };
        match api::put::<_, ()>(&format!("/vaults/{vault}/objects/{note}/key"), &req).await {
            Ok(()) => {
                step(|c| {
                    if let Some(r) = c.replicas.get_mut(vault) {
                        r.doc_keys.insert(note.to_string(), ring);
                    }
                    // A new note's own key needs no registering any more.
                    if let Some(o) = c.outboxes.get_mut(vault) {
                        o.key_registered(note);
                    }
                    state::persist_new_keys(c, vault, &[]);
                });
                return Ok(());
            }
            // Someone else started sharing it, or new changes arrived: reload and retry.
            Err(e) if (e.status == 409 || e.status == 412) && attempt < 2 => {
                state::reload_vault_keys(vault.to_string()).await;
                util::sleep(300).await;
            }
            Err(e) => return Err(e.message),
        }
    }
    Err("Could not prepare the note for sharing; please try again.".into())
}

/// Stop sharing a note with someone, with the note's new key for everyone
/// else in the same request, so they can't read what is written from now on.
pub async fn unshare_note(vault: &str, note: &str, user_id: &str) -> Result<(), String> {
    for attempt in 0..2 {
        let log_entry = step(|c| {
            state::log_entry(
                c,
                vault,
                LogBody::Unshare {
                    object_id: note.to_string(),
                    user_id: user_id.to_string(),
                },
            )
        });
        let r = note_rotation(vault, note, Some(user_id)).await?;
        let req = RemoveShareRequest {
            log_entry,
            rotation: Some(r.req.clone()),
        };
        match api::delete_with(
            &format!("/vaults/{vault}/objects/{note}/shares/{user_id}"),
            &req,
        )
        .await
        {
            Ok(()) => {
                state::reload_log(vault).await;
                r.store(vault, note);
                state::ui().shares_rev.update(|v| *v += 1);
                return Ok(());
            }
            // Recipients, keys or the log changed meanwhile: retry once.
            Err(e) if (e.status == 409 || e.status == 412) && attempt == 0 => {
                state::reload_vault_keys(vault.to_string()).await;
                state::reload_log(vault).await;
            }
            Err(e) => return Err(e.message),
        }
    }
    Err("The note's recipients keep changing; please try again.".into())
}

/// The log entry for sharing a note with `user` (their key pinned, and
/// their post-quantum keys: the log's, else those `kem` checked once the
/// server takes them, #79), if the vault has a log.
fn share_entry(
    vault: &str,
    note: &str,
    user: &PublicUser,
    role: &Role,
    kem: &engine::KemKeys,
) -> Option<LogEntry> {
    let key = user.account_key.as_ref()?.verify().ok()?;
    step(|c| {
        let hybrid = state::pq::takes_hybrid(c).ok()?;
        let member =
            state::member_log(c, vault).listing(&user.id, role.clone(), Some(&key), kem, hybrid);
        state::log_entry(
            c,
            vault,
            LogBody::Share {
                object_id: note.to_string(),
                member,
            },
        )
    })
}

pub async fn set_note_share_role(
    vault: &str,
    note: &str,
    user_id: &str,
    role: Role,
) -> Result<(), String> {
    let user = match step(|c| c.users.get(user_id).cloned()) {
        Some(u) => u,
        None => api::get::<PublicUser>(&format!("/users/{user_id}"))
            .await
            .map_err(|e| e.message)?,
    };
    check_trust(&user)?;
    let r = api::patch::<_, ()>(
        &format!("/vaults/{vault}/objects/{note}/shares/{user_id}"),
        &UpdateMemberRequest {
            log_entry: share_entry(vault, note, &user, &role, &engine::KemKeys::none()),
            role,
        },
    )
    .await
    .map_err(|e| e.message);
    state::reload_log(vault).await;
    r
}

/// New document key for a shared note, for its current recipients.
pub async fn rotate_note_key(vault: &str, note: &str) -> Result<(), String> {
    for attempt in 0..2 {
        let r = note_rotation(vault, note, None).await?;
        match api::put::<_, ()>(&format!("/vaults/{vault}/objects/{note}/key"), &r.req).await {
            Ok(()) => {
                r.store(vault, note);
                return Ok(());
            }
            // Recipients or keys changed meanwhile: reload and retry once.
            Err(e) if (e.status == 409 || e.status == 412) && attempt == 0 => {
                state::reload_vault_keys(vault.to_string()).await
            }
            Err(e) => return Err(e.message),
        }
    }
    Err("The note's recipients keep changing; please try again.".into())
}

/// A note's new key, prepared for the server ([`note_rotation`]).
struct NoteRotation {
    next: notekpr_core::keys::VaultKeyring,
    req: ObjectKeyUpdate,
    /// Whether anyone keeps the note (or is left out of its key for now).
    shared: bool,
}

impl NoteRotation {
    /// The server took it: keep the key.
    fn store(self, vault: &str, note: &str) {
        step(|c| {
            if let Some(r) = c.replicas.get_mut(vault) {
                r.doc_keys.insert(note.to_string(), self.next);
                if !self.shared {
                    r.shared.remove(note);
                }
            }
        });
        state::ui().tree_rev.update(|v| *v += 1);
    }
}

/// The note's new key for its recipients but `removing`. Never wrapped to a
/// key that changed since it was pinned: such people are left out of it
/// until verified (sharing the note with them again gives it).
async fn note_rotation(
    vault: &str,
    note: &str,
    removing: Option<&str>,
) -> Result<NoteRotation, String> {
    // Only to whom the log as it is now has the note shared with.
    state::fresh_log(vault).await?;
    let shares: Vec<ObjectShareInfo> = api::get(&format!("/vaults/{vault}/objects/{note}/shares"))
        .await
        .map_err(|e| e.message)?;
    let shares = shares
        .into_iter()
        .filter(|s| Some(s.user.id.as_str()) != removing)
        .collect();
    let (users, mut changed) = note_recipients(vault, note, shares);
    // Their post-quantum keys (#77; the log's, #79): anyone refused is
    // left out too.
    let kem = state::pq::kem_keys(Some(vault), &[], &users).await?;
    let (users, out): (Vec<PublicUser>, Vec<PublicUser>) =
        users.into_iter().partition(|u| !kem.refuses(&u.id));
    changed.extend(out);
    let hybrid = step(state::pq::takes_hybrid)?;
    let made = step(|c| {
        let r = c.replicas.get(vault)?;
        let ring = r.doc_keys.get(note)?;
        let meta = r.index.get(note).map(|e| ObjectMeta::of(&e));
        let meta = meta.unwrap_or_default();
        let made = engine::rotate_object_key(&r.keyring, ring, note, &meta, &users, &kem.kem);
        Some(made.map(|(next, mut req)| {
            if let Some(a) = &c.account {
                notekpr_sync::members::sign_grants(
                    a,
                    vault,
                    note,
                    &next,
                    &mut req.envelopes,
                    hybrid,
                );
            }
            (next, req)
        }))
    });
    let (next, mut req) = match made {
        Some(Ok(x)) => x,
        Some(Err(e)) => return Err(e.to_string()),
        None => return Err("This note's key isn't loaded yet; please try again.".into()),
    };
    req.without = changed.iter().map(|u| u.id.clone()).collect();
    if !changed.is_empty() {
        info(format!(
            "The note's new key went to everyone except {}: their encryption key changed (or the vault's history doesn't show the note shared with them). Compare fingerprints with them, then share the note with them again.",
            changed
                .iter()
                .map(|u| u.display_name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(NoteRotation {
        next,
        req,
        shared: !users.is_empty() || !changed.is_empty(),
    })
}

/// Who gets a note's new key, of the people the server lists for it: those
/// the log has it shared with (that role, that key) whose key we still
/// trust. The others, left out on purpose: a key that changed since it was
/// pinned, or someone the log doesn't have it shared with.
pub(super) fn note_recipients(
    vault: &str,
    note: &str,
    shares: Vec<ObjectShareInfo>,
) -> (Vec<PublicUser>, Vec<PublicUser>) {
    let (ok, out): (Vec<ObjectShareInfo>, Vec<ObjectShareInfo>) =
        shares.into_iter().partition(|s| {
            s.user.account_key.is_some()
                && check_trust(&s.user).is_ok()
                && step(|c| state::vouched_share(c, vault, note, s))
        });
    (
        ok.into_iter().map(|s| s.user).collect(),
        out.into_iter().map(|s| s.user).collect(),
    )
}

/// Shared notes carry their title and icon encrypted for their recipients.
pub(super) async fn update_note_meta(vault: String, note: String) {
    for _ in 0..2 {
        let ct = step(|c| {
            let r = c.replicas.get(&vault)?;
            let ring = r.doc_keys.get(&note)?;
            let meta = ObjectMeta::of(&r.index.get(&note)?);
            meta.encrypt(ring, &note).ok()
        });
        let Some(encrypted_meta) = ct else { return };
        match api::put::<_, ()>(
            &format!("/vaults/{vault}/objects/{note}/meta"),
            &ObjectMetaUpdate { encrypted_meta },
        )
        .await
        {
            Err(e) if e.status == 412 => state::reload_vault_keys(vault.clone()).await,
            _ => return,
        }
    }
}

/// Remove a note someone shared with us from our list.
pub async fn leave_shared_note(vault: &str, note: &str) {
    let uid = step(|c| c.user_id.clone());
    match api::delete(&format!("/vaults/{vault}/objects/{note}/shares/{uid}")).await {
        Ok(()) | Err(api::Error { status: 404, .. }) => {
            state::navigate(Route::Home);
            state::refresh_shares().await;
        }
        Err(e) => error(e.message),
    }
}
