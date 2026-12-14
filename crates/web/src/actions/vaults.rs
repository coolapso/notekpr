//! Vaults: creating them, their name, icon, picture and settings,
//! archiving, deleting and leaving them.

use super::*;

// ------------------------------------------------------------------ vaults

pub async fn create_vault(name: String) -> Option<String> {
    if notekpr_core::quick::is_reserved_name(&name) {
        error(notekpr_core::quick::reserved_name_message());
        return None;
    }
    match create_vault_of(&name, VaultKind::Regular).await {
        Ok(v) => v,
        Err(e) => {
            error(format!("Could not create the vault: {e}"));
            None
        }
    }
}

/// Create a vault of `kind` named `name`. `Ok(None)`: nothing to make (no
/// name, no keys) or, for quick notes, they exist already.
pub async fn create_vault_of(name: &str, kind: VaultKind) -> Result<Option<String>, String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Ok(None);
    }
    let made = step(|c| {
        // Sealed to our own KEM key once the server takes them (#77).
        let kem = match state::pq::own(c) {
            Ok(k) => k,
            Err(e) => return Some(Err(e)),
        };
        // Its log starts with our post-quantum keys once the server takes
        // hybrid signatures (#79).
        let hybrid = match state::pq::takes_hybrid(c) {
            Ok(h) => h,
            Err(e) => return Some(Err(e)),
        };
        let a = c.account.as_ref()?;
        Some(
            engine::new_vault(a, &c.user_id, &VaultMeta::named(&name), now(), &kem, hybrid)
                .map_err(|e| e.to_string()),
        )
    });
    let (mut req, ring) = match made {
        Some(Ok(x)) => x,
        Some(Err(e)) => return Err(e),
        None => return Ok(None),
    };
    req.kind = kind;
    // Signed from its start, by this (`sign_made_vault` below), claimed
    // before the server lists it: no refresh meanwhile signs it from a
    // later point.
    step(|c| c.signing_logs.insert(req.id.clone()));
    let info: VaultInfo = match api::post("/vaults", &req).await {
        Ok(i) => i,
        Err(e) => {
            step(|c| c.signing_logs.remove(&req.id));
            if e.status == 409 && kind == VaultKind::QuickNotes {
                return Ok(None);
            }
            return Err(e.to_string());
        }
    };
    if info.id != req.id {
        step(|c| c.signing_logs.remove(&req.id));
        return Err("the server answered for another vault".into());
    }
    let id = info.id.clone();
    let note_keys = state::ui()
        .server
        .get_untracked()
        .is_some_and(|s| s.note_keys);
    step(|c| {
        // Its membership log starts with its creation.
        let log = c.account.as_ref().and_then(|a| {
            notekpr_sync::members::MemberLog::verify(
                &id,
                &a.public(),
                req.log_entry.clone().into_iter().collect(),
                None,
            )
            .ok()
        });
        if let Some(log) = log {
            crate::storage::set_log_seen(&c.user_id, &id, log.head());
            if notekpr_sync::members::note_head(&mut c.prefs.log_heads, &id, log.head()) {
                state::save_prefs(c);
            }
            c.member_logs.insert(id.clone(), log);
        }
        let r = VaultReplica::new(&id, Role::Owner, ring, VaultMeta::named(&name));
        c.replicas.insert(id.clone(), r);
        c.outboxes.entry(id.clone()).or_default().note_keys = note_keys;
        c.vault_infos.insert(id.clone(), info);
        // A brand-new vault has nothing to catch up on.
        c.loaded.insert(id.clone());
        state::send(
            c,
            &ClientMessage::Subscribe {
                vault_id: id.clone(),
                since: Some(0),
                object_id: None,
            },
        );
    });
    // Every change to the new vault is signed by its author from the start:
    // the server stored that with it (`signed_from_start`); if it didn't, we
    // require it now, from its start too.
    state::reload_log(&id).await;
    state::sign_made_vault(id.clone()).await;
    step(|c| state::publish_vaults(c));
    Ok(Some(id))
}

/// Change the vault's metadata (its name, icon or picture; the owner's to
/// change) and store it, encrypted. `false` if that failed (and was said).
pub async fn update_vault_meta(
    vault: &str,
    change: impl FnOnce(&mut VaultMeta) -> Result<(), String>,
) -> bool {
    let made = step(|c| {
        let r = c.replicas.get(vault)?;
        let mut meta = r.meta.clone();
        Some(change(&mut meta).and_then(|()| {
            let ct = meta.encrypt(&r.keyring).map_err(|e| e.to_string())?;
            Ok((meta, ct))
        }))
    });
    let (meta, ct) = match made {
        Some(Ok(x)) => x,
        Some(Err(e)) => {
            error(e);
            return false;
        }
        None => return false,
    };
    match api::patch::<_, VaultInfo>(
        &format!("/vaults/{vault}"),
        &UpdateVaultRequest {
            encrypted_meta: Some(ct),
            archived: None,
            ..Default::default()
        },
    )
    .await
    {
        Ok(i) => {
            step(|c| {
                if let Some(r) = c.replicas.get_mut(vault) {
                    r.meta = meta;
                }
                c.vault_infos.insert(vault.to_string(), i);
                state::publish_vaults(c);
            });
            true
        }
        Err(e) => {
            error(e.message);
            false
        }
    }
}

pub async fn rename_vault(vault: &str, name: &str) -> bool {
    let name = name.trim().to_string();
    update_vault_meta(vault, |m| {
        if notekpr_core::quick::is_reserved_name(&name) {
            return Err(notekpr_core::quick::reserved_name_message());
        }
        m.name = name;
        Ok(())
    })
    .await
}

/// An emoji (or a few characters) for the vault, instead of its picture;
/// blank removes both.
pub async fn set_vault_icon(vault: &str, icon: &str) -> bool {
    update_vault_meta(vault, |m| {
        m.set_icon(icon).map_err(|e| e.to_string())?;
        m.picture = None;
        Ok(())
    })
    .await
}

/// A picture for the vault, made from an image file.
pub async fn set_vault_picture(vault: &str, file: web_sys::File) -> bool {
    match picture_from(&file, Picture::VAULT).await {
        Ok(p) => set_vault_picture_to(vault, p).await,
        Err(e) => {
            error(e);
            false
        }
    }
}

/// A picture for the vault, one already made (a recent one).
pub async fn set_vault_picture_to(vault: &str, p: Picture) -> bool {
    update_vault_meta(vault, |m| {
        m.picture = Some(p);
        Ok(())
    })
    .await
}

/// The middle square of an image, at most `size` pixels, encoded again —
/// WebP where the browser can — and smaller until it fits.
pub async fn picture_from(file: &web_sys::File, size: PictureSize) -> Result<Picture, String> {
    let img = util::load_picture_source(file, size.side).await.ok_or(
        if crate::desktop::is_desktop() {
            "That file isn't an image notekpr can open."
        } else {
            "That file isn't an image this browser can open."
        },
    )?;
    let largest = img.natural_width().min(img.natural_height()).min(size.side);
    let mut sides = vec![largest];
    sides.extend(
        [size.side * 3 / 4, size.side / 2, size.side * 3 / 8]
            .into_iter()
            .filter(|s| *s < largest),
    );
    // Keeping transparency first; JPEG (on white) only if nothing else fits.
    for (mime, opaque) in [("image/webp", false), ("image/jpeg", true)] {
        for &side in &sides {
            if let Some((ty, data)) = util::encode_square(&img, side, mime, 0.85, opaque)
                && let Ok(p) = Picture::new(&ty, data, size)
            {
                return Ok(p);
            }
        }
    }
    Err("That picture couldn't be made small enough; try a simpler one.".into())
}

pub async fn set_archived(vault: &str, archived: bool) {
    match api::patch::<_, VaultInfo>(
        &format!("/vaults/{vault}"),
        &UpdateVaultRequest {
            encrypted_meta: None,
            archived: Some(archived),
            ..Default::default()
        },
    )
    .await
    {
        Ok(i) => step(|c| {
            c.vault_infos.insert(vault.to_string(), i);
            state::publish_vaults(c);
        }),
        Err(e) => error(e.message),
    }
}

/// Let viewers (and people the vault's notes are shared with read-only)
/// comment, or not (owner).
pub async fn set_viewers_comment(vault: &str, on: bool) {
    match api::patch::<_, VaultInfo>(
        &format!("/vaults/{vault}"),
        &UpdateVaultRequest {
            viewers_comment: Some(on),
            ..Default::default()
        },
    )
    .await
    {
        Ok(i) => step(|c| {
            c.vault_infos.insert(vault.to_string(), i);
            state::publish_vaults(c);
        }),
        Err(e) => error(e.message),
    }
}

pub async fn delete_vault(vault: &str) {
    match api::delete(&format!("/vaults/{vault}")).await {
        Ok(()) => {
            step(|c| {
                c.replicas.remove(vault);
                c.vault_infos.remove(vault);
                state::publish_vaults(c);
            });
            navigate(Route::Home);
            success("Vault deleted.");
        }
        Err(e) => error(e.message),
    }
}

pub async fn leave_vault(vault: &str) {
    let mut attempt = 0;
    let left = loop {
        let (uid, log_entry) = step(|c| {
            let body = LogBody::Leave {
                user_id: c.user_id.clone(),
            };
            (c.user_id.clone(), state::log_entry(c, vault, body))
        });
        let r = api::delete_with(
            &format!("/vaults/{vault}/members/{uid}"),
            &RemoveMemberRequest {
                log_entry,
                ..Default::default()
            },
        )
        .await;
        match r {
            // Someone else changed who is in it since we last looked.
            Err(e) if e.status == 409 && e.message.contains("changed meanwhile") && attempt < 3 => {
                attempt += 1;
                state::reload_log(vault).await;
            }
            r => break r,
        }
    };
    match left {
        Ok(()) => {
            step(|c| {
                c.replicas.remove(vault);
                c.vault_infos.remove(vault);
                state::publish_vaults(c);
            });
            navigate(Route::Home);
        }
        Err(e) => error(e.message),
    }
}
