//! The WebSocket: catch-up, live updates, acknowledgements, pushing local
//! edits, unsent changes kept in local storage, compaction.
//!
//! Most of this works on the state it is given (`c: &mut Core`). The edges
//! are the socket's message handler, timers, the background tasks, and
//! [`after_apply`], which pushes received content into the open editor.

use super::*;
use notekpr_sync::SnapshotAction;

// ------------------------------------------------------------------ socket

pub(super) fn connect_socket() {
    let Some(token) = api::token() else { return };
    let on_message = Rc::new(|m: ServerMessage| on_server_message(m));
    let on_state = Rc::new(|s: ConnState| {
        let ui = ui();
        ui.conn.set(s);
        if s != ConnState::Open {
            step(store_pending_offline);
        }
    });
    let sock = Socket::new(token, on_message, on_state);
    step(|c| c.socket = Some(sock));
}

/// Hand a message to the socket; false if it isn't open.
pub fn send(c: &Core, m: &ClientMessage) -> bool {
    match &c.socket {
        Some(s) if s.is_ready() => s.send(m),
        _ => false,
    }
}

pub(super) fn subscribe(c: &mut Core, vault_id: &str) {
    if let Some(since) = c.replicas.get(vault_id).map(|r| r.seq) {
        let sent = send(
            c,
            &ClientMessage::Subscribe {
                vault_id: vault_id.to_string(),
                since: Some(since),
                object_id: None,
            },
        );
        if sent {
            c.awaiting.insert((vault_id.to_string(), None));
        }
    }
}

/// The socket's message handler (an edge).
pub(super) fn on_server_message(m: ServerMessage) {
    match m {
        ServerMessage::Ready { conn_id, .. } => {
            let offline_start = step(|c| {
                c.conn_id = conn_id;
                c.presence_note = None;
                c.awaiting.clear();
                // Subscribing again, we hear afresh which vaults are full.
                c.full.clear();
                ui().full.set(BTreeSet::new());
                let vaults: Vec<String> = c
                    .replicas
                    .iter()
                    .filter(|(_, r)| r.member)
                    .map(|(k, _)| k.clone())
                    .collect();
                for v in vaults {
                    subscribe(c, &v);
                }
                let shares: Vec<(String, String)> = c
                    .shares
                    .iter()
                    .filter(|(_, s)| s.error.is_none())
                    .map(|(k, _)| k.clone())
                    .collect();
                for (v, n) in shares {
                    subscribe_share(c, &v, &n);
                }
                send_presence(c);
                std::mem::take(&mut c.offline_start)
            });
            if offline_start {
                leptos::task::spawn_local(offline::finish_online());
            }
            // What changed while we weren't connected.
            leptos::task::spawn_local(refresh_invitations());
            leptos::task::spawn_local(super::pq::reconnected());
        }
        ServerMessage::Changes { vault_id, changes } => {
            let applied = step(|c| {
                // Notes deleted for good while we had unsent edits of them
                // (we were offline, say): keep our version as a new note
                // before the purge drops it, as for a live `purged`.
                let rescued: Vec<String> = c
                    .replicas
                    .get(&vault_id)
                    .map(|r| {
                        changes
                            .purged
                            .iter()
                            .map(|p| p.object_id.clone())
                            .filter(|o| {
                                !r.purged.contains(o) && r.pending.iter().any(|p| &p.object_id == o)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for o in &rescued {
                    rescue(c, &vault_id, o);
                }
                let r = c.replicas.get_mut(&vault_id)?;
                let (applied, errors) = r.apply_changes(&changes);
                if !errors.is_empty() {
                    util::warn(&format!(
                        "{} items in vault could not be decrypted",
                        errors.len()
                    ));
                }
                if r.needs_keys() {
                    keys_missing(c, &vault_id);
                }
                super::members::log_missing(c, &vault_id);
                Some(applied)
            });
            if let Some(a) = applied {
                after_apply(&vault_id, a);
            }
        }
        ServerMessage::Synced {
            vault_id,
            head_seq,
            object_id,
        } => match object_id {
            Some(o) => on_share_synced(&vault_id, &o, head_seq),
            None => on_synced(&vault_id, head_seq),
        },
        ServerMessage::Update { vault_id, update } => {
            let applied = step(|c| {
                if let Some(s) = c
                    .shares
                    .get_mut(&(vault_id.clone(), update.object_id.clone()))
                {
                    s.seq = s.seq.max(update.seq);
                }
                let res = c
                    .replicas
                    .get_mut(&vault_id)
                    .map(|r| r.apply_update(&update));
                let applied = match res {
                    Some(Ok(applied)) => Some(applied),
                    Some(Err(e)) if engine::missing_key(&e) => {
                        keys_missing(c, &vault_id);
                        None
                    }
                    Some(Err(e)) => {
                        util::warn(&format!("could not apply update: {e}"));
                        None
                    }
                    None => None,
                };
                super::members::log_missing(c, &vault_id);
                applied
            });
            if let Some(a) = applied {
                after_apply(&vault_id, a);
            }
        }
        ServerMessage::Ack {
            vault_id,
            results,
            rejected,
        } => {
            let limits = limits();
            step(|c| {
                let reaction = {
                    let Some(r) = c.replicas.get_mut(&vault_id) else {
                        return;
                    };
                    let o = c.outboxes.entry(vault_id.clone()).or_default();
                    o.on_ack(r, &results, true);
                    o.on_rejected(r, &rejected, &limits)
                };
                persist_pending(c, &vault_id);
                update_pending_count(c);
                maybe_compact(c, &vault_id);
                crate::cache::schedule(c);
                react(c, &vault_id, reaction);
            });
            // Comments sent from here are now stored.
            ui().comments_rev.update(|n| *n += 1);
        }
        ServerMessage::SnapshotCreated {
            vault_id,
            object_id,
            ..
        } => {
            step(|c| {
                if let Some(r) = c.replicas.get_mut(&vault_id) {
                    r.snapshot_created(&object_id);
                }
            });
        }
        ServerMessage::Purged {
            vault_id,
            object_id,
            seq,
        } => {
            let applied = step(|c| {
                // Someone permanently deleted a note we still had unsent
                // edits for: keep our version as a new note.
                let had_pending = c
                    .replicas
                    .get(&vault_id)
                    .is_some_and(|r| r.pending.iter().any(|p| p.object_id == object_id));
                if had_pending {
                    rescue(c, &vault_id, &object_id);
                }
                let quick = c.is_quick_notes(&vault_id);
                let drawing = is_drawing(c, &vault_id, &object_id);
                let r = c.replicas.get_mut(&vault_id)?;
                let o = c.outboxes.entry(vault_id.clone()).or_default();
                o.drop_object(r, &object_id);
                // A note deleted for good makes room in the quick notes.
                if quick && o.room_freed(r) > 0 {
                    persist_pending(c, &vault_id);
                    send_planned(c, &vault_id);
                }
                // A drawing for another drawing, in any vault (the limit is
                // per person).
                if drawing {
                    room_freed(c);
                }
                let r = c.replicas.get_mut(&vault_id)?;
                let applied = r.apply_purge(&object_id, seq);
                if had_pending {
                    // A push with updates of the purged note is refused as a
                    // whole: send the others again, without the dropped ones.
                    persist_pending(c, &vault_id);
                    resend_pending(c, &vault_id);
                }
                Some(applied)
            });
            if let Some(a) = applied {
                after_apply(&vault_id, a);
            }
        }
        ServerMessage::Restored {
            vault_id,
            object_id,
            seq,
        } => {
            let applied = step(|c| {
                c.replicas
                    .get_mut(&vault_id)
                    .map(|r| r.apply_restore(&object_id, seq))
            });
            if let Some(a) = applied {
                after_apply(&vault_id, a);
            }
        }
        ServerMessage::Snapshot { vault_id, snapshot } => {
            let applied = step(|c| {
                c.replicas
                    .get_mut(&vault_id)
                    .and_then(|r| r.apply_snapshot(&snapshot).ok())
            });
            if let Some(a) = applied {
                after_apply(&vault_id, a);
            }
        }
        ServerMessage::Awareness {
            vault_id,
            object_id,
            from_user,
            from_conn,
            payload,
        } => on_awareness(&vault_id, &object_id, &from_user, from_conn, &payload),
        ServerMessage::VaultEvent { vault_id, event } => on_vault_event(vault_id, event),
        ServerMessage::ObjectEvent {
            vault_id,
            object_id,
            event,
        } => on_object_event(vault_id, object_id, event),
        ServerMessage::UserEvent { event } => match event {
            UserEventKind::DevicePending | UserEventKind::DevicesChanged => {
                leptos::task::spawn_local(refresh_pending_devices());
            }
            UserEventKind::VaultsChanged => leptos::task::spawn_local(async {
                refresh_vaults().await;
                refresh_shares().await;
            }),
            UserEventKind::SharesChanged => leptos::task::spawn_local(refresh_shares_announcing()),
            UserEventKind::InvitationsChanged => leptos::task::spawn_local(refresh_invitations()),
            UserEventKind::SessionRevoked => {
                sign_out_local(Some("This session was signed out.".into()))
            }
            // An event from a newer release: reload the lists it may be about.
            UserEventKind::Other => leptos::task::spawn_local(async {
                refresh_vaults().await;
                refresh_shares().await;
                refresh_pending_devices().await;
                refresh_invitations().await;
            }),
        },
        ServerMessage::Error {
            code,
            message,
            vault_id,
            retry_after,
        } => {
            // (Older servers refuse whole pushes; newer ones list single
            // refused updates in the acknowledgement, see `react`.)
            if code == ERROR_WRITE_LIMIT || code == ERROR_SUSPENDED {
                // Held back for a while (a suspension also ends the
                // connection): the push waits in this browser until then.
                step(|c| {
                    if let Some(o) = vault_id.as_ref().and_then(|v| c.outboxes.get_mut(v)) {
                        o.connection_reset();
                    }
                    set_held(c, retry_after, code == ERROR_SUSPENDED);
                });
            } else if code == ERROR_RATE_LIMITED {
                // Refused before it was handled (too many at once): the push,
                // or the subscription, again in a moment.
                step(|c| {
                    if let Some(o) = vault_id.as_ref().and_then(|v| c.outboxes.get_mut(v)) {
                        o.connection_reset();
                    }
                    retry_refused(c, retry_after);
                });
            } else if code == ERROR_VAULT_FULL {
                // It filled up while this push was on its way (a `vault_full`
                // saying so follows): the push waits for room.
                if let Some(v) = vault_id {
                    step(|c| {
                        if let Some(o) = c.outboxes.get_mut(&v) {
                            o.connection_reset();
                        }
                        set_vault_full(c, &v, true);
                    });
                }
            } else if code == ERROR_READ_ONLY {
                // The server turned read-only while this push was on its
                // way: it goes out again once a `mode` says it may (or with
                // the next flush, if that `mode` crossed this refusal).
                step(|c| {
                    if let Some(o) = vault_id.as_ref().and_then(|v| c.outboxes.get_mut(v)) {
                        o.connection_reset();
                    }
                    if c.read_only.is_none() {
                        c.flush.run(READ_ONLY_RETRY_MS, || step(flush_now));
                    }
                });
            } else if code == ERROR_UPDATE_REQUIRED {
                api::outdated();
            } else if code == "unauthorized" {
                // The socket's sign-in was refused: the session is gone (a
                // browser can't see why a WebSocket closed, so only this says
                // so — otherwise we'd retry and show "offline" for ever).
                api::unauthorized();
            } else if code == "stale_key"
                && let Some(v) = vault_id
            {
                leptos::task::spawn_local(reload_keys_and_resend(v));
            } else if code == "not_found" && vault_id.is_some() {
                leptos::task::spawn_local(async {
                    refresh_vaults().await;
                    refresh_shares().await;
                });
            } else if code == "too_large" {
                if let Some(v) = vault_id {
                    leptos::task::spawn_local(on_too_large(v));
                }
            } else if code == "forbidden" {
                error(format!("Not allowed: {message}"));
            } else if code == "conflict" {
                // e.g. a note was permanently deleted elsewhere while we edited it.
                error(message);
                // The whole push was refused: send the rest of it again.
                if let Some(v) = vault_id {
                    step(|c| {
                        if drop_rejected(c, &v) {
                            resend_pending(c, &v);
                        }
                    });
                }
            } else {
                util::warn(&format!("server error {code}: {message}"));
            }
        }
        ServerMessage::Pong { .. } => {}
        ServerMessage::Mode { read_only } => {
            if step(|c| set_read_only(c, read_only)) {
                // Refused while the server was read-only: tried again.
                leptos::task::spawn_local(super::pq::upgrade());
            }
        }
        ServerMessage::VaultFull {
            vault_id,
            full,
            server,
        } => {
            ui().server_full.set(full && server);
            step(|c| set_vault_full(c, &vault_id, full))
        }
    }
}

/// Whether a vault takes new content. A full one keeps its edits queued
/// (and stored in this browser); once it has room, they all go out.
fn set_vault_full(c: &mut Core, vault_id: &str, full: bool) {
    let changed = if full {
        c.full.insert(vault_id.to_string())
    } else {
        c.full.remove(vault_id)
    };
    if !changed {
        return;
    }
    ui().full.set(c.full.clone());
    if full {
        update_pending_count(c);
    } else {
        resend_pending(c, vault_id);
    }
}

/// After a push refused as read-only without a `mode` saying so: try again.
const READ_ONLY_RETRY_MS: i32 = 15_000;

/// Changes held back are tried again after this long at most, even if the
/// server said later: an administrator may give more room, or lift a
/// suspension, meanwhile.
const HELD_RETRY_MS: i64 = 15 * 60_000;

/// The server holds this person's changes back for `retry_after` seconds
/// (their daily write allowance is used up, or the account is suspended:
/// docs/protocol.md §9): edits wait in this browser, and say until when;
/// then — or after [`HELD_RETRY_MS`] — everything is sent again.
pub(super) fn set_held(c: &mut Core, retry_after: Option<u64>, suspended: bool) {
    let wait = retry_after.unwrap_or(60).max(1) as i64 * 1000;
    let held = Held {
        until: util::now_ms() + wait,
        suspended,
    };
    c.held = Some(held);
    ui().held.set(Some(held));
    update_pending_count(c);
    util::set_timeout((wait.min(HELD_RETRY_MS) + 1000) as i32, move || {
        step(|c| {
            // Unless another hold came meanwhile.
            if c.held == Some(held) {
                c.held = None;
                ui().held.set(None);
                flush_now(c);
                // Changes set aside to go out in a revision, too.
                let vaults: Vec<String> = c.outboxes.keys().cloned().collect();
                for v in vaults {
                    carry(c, &v);
                }
            }
        })
    });
}

/// The server refused a push or a subscription for now: after `retry_after`
/// seconds, the subscriptions that haven't said `synced` are sent again and
/// so are the pushes — once, however many were refused meanwhile.
fn retry_refused(c: &mut Core, retry_after: Option<u64>) {
    if std::mem::replace(&mut c.retrying, true) {
        return;
    }
    let wait = retry_after.unwrap_or(1).clamp(1, 60) as i32 * 1000;
    util::set_timeout(wait + (js_sys::Math::random() * 500.0) as i32, || {
        step(|c| {
            c.retrying = false;
            let awaiting: Vec<(String, Option<String>)> = c.awaiting.iter().cloned().collect();
            for (v, note) in awaiting {
                match note {
                    None => subscribe(c, &v),
                    Some(n) => subscribe_share(c, &v, &n),
                }
            }
            flush_now(c);
        })
    });
}

/// The server says whether it accepts changes. While it doesn't, edits stay
/// queued (and stored in this browser); once it does, they all go out.
/// Whether the server accepts changes again.
fn set_read_only(c: &mut Core, read_only: Option<ReadOnly>) -> bool {
    let was = std::mem::replace(&mut c.read_only, read_only);
    ui().read_only.set(read_only);
    let again = was.is_some() && read_only.is_none();
    if again {
        let vaults: Vec<String> = c.replicas.keys().cloned().collect();
        for v in vaults {
            resend_pending(c, &v);
        }
    }
    again
}

/// What to do after the server's answer to a push (see `notekpr_sync::Reaction`).
pub(super) fn react(c: &mut Core, vault_id: &str, re: notekpr_sync::Reaction) {
    if !re.held.is_empty() {
        report_held(c, vault_id, &re.held);
    }
    for object in &re.purged {
        if c.replicas
            .get(vault_id)
            .is_some_and(|r| r.member && !r.purged.contains(object))
        {
            rescue(c, vault_id, object);
        }
    }
    if re.reload_keys {
        leptos::task::spawn_local(reload_keys_and_resend(vault_id.to_string()));
    } else if re.resend {
        send_planned(c, vault_id);
    }
}

/// The server refused updates encrypted with an outdated key (a note got
/// its own key, or a key was rotated): reload keys, then send again.
pub(super) async fn reload_keys_and_resend(v: String) {
    let (before, member) = step(|c| (key_epochs(c, &v), is_member(c, &v)));
    if member {
        reload_vault_keys(v.clone()).await;
    } else {
        let notes: Vec<String> = step(|c| {
            c.shares
                .keys()
                .filter(|(x, _)| *x == v)
                .map(|(_, n)| n.clone())
                .collect()
        });
        for n in notes {
            reload_share_keys(&v, &n).await;
        }
    }
    step(|c| {
        if key_epochs(c, &v) != before {
            resend_pending(c, &v);
        } else {
            util::warn("server refused our key, and no newer key is available");
        }
    });
}

/// Our unsent changes to a note are lost because someone deleted it for
/// good: keep our version as a new note.
fn rescue(c: &Core, vault_id: &str, object_id: &str) {
    let Some(r) = c.replicas.get(vault_id) else {
        return;
    };
    let text = r.note_text(object_id);
    if text.is_empty() {
        return;
    }
    let title = r
        .index
        .get(object_id)
        .map(|e| e.title().to_string())
        .unwrap_or_else(|| "Untitled".into());
    let v = vault_id.to_string();
    leptos::task::spawn_local(async move {
        let name = format!("{title} (recovered)");
        crate::actions::create_note_with(&v, "", &name, &text).await;
        info(format!(
            "“{title}” was deleted by someone else; your unsent changes were saved as “{name}”."
        ));
    });
}

/// Current key epochs of a replica (vault key and every document key).
pub(super) fn key_epochs(c: &Core, vault: &str) -> Vec<(String, Option<u32>)> {
    let Some(r) = c.replicas.get(vault) else {
        return vec![];
    };
    let mut v: Vec<(String, Option<u32>)> = r
        .doc_keys
        .iter()
        .map(|(o, k)| (o.clone(), k.current_epoch()))
        .collect();
    v.push((String::new(), r.keyring.current_epoch()));
    v.sort();
    v
}

/// Pending updates for purged objects can never succeed (the text is kept
/// in a new note by the `Purged` handler). Returns whether any were dropped.
pub(super) fn drop_rejected(c: &mut Core, vault_id: &str) -> bool {
    let dropped = {
        let Some(r) = c.replicas.get_mut(vault_id) else {
            return false;
        };
        let before = r.pending.len();
        let purged = r.purged.clone();
        let o = c.outboxes.entry(vault_id.to_string()).or_default();
        for object in &purged {
            o.drop_object(r, object);
        }
        r.pending.len() != before
    };
    persist_pending(c, vault_id);
    update_pending_count(c);
    dropped
}

/// The first catch-up of a vault (or a later one) is complete (an edge).
pub(super) fn on_synced(vault_id: &str, head: i64) {
    let (rolled_back, applied, first_sync) = step(|c| {
        c.awaiting.remove(&(vault_id.to_string(), None));
        c.loaded.insert(vault_id.to_string());
        let first = c.synced.insert(vault_id.to_string());
        if first {
            super::mentions::mentions_seen_at_start(c, vault_id);
        }
        let rolled_back = c
            .replicas
            .get_mut(vault_id)
            .map(|r| {
                // The server's history went backwards: queue our full state.
                let rb = head < r.max_head_seen;
                if rb {
                    notekpr_sync::recover_from_rollback(r, head);
                }
                r.synced(head);
                rb
            })
            .unwrap_or(false);
        let seen = c
            .replicas
            .get(vault_id)
            .map(|r| r.max_head_seen)
            .unwrap_or(head);
        storage::set_head_seen(&c.user_id, vault_id, seen);
        let applied = if first {
            restore_stored_pending(c, vault_id)
        } else {
            engine::Applied::default()
        };
        resend_pending(c, vault_id);
        maybe_compact(c, vault_id);
        crate::cache::schedule(c);
        if first {
            show_loaded(c, vault_id);
        }
        (rolled_back, applied, first)
    });
    after_apply(vault_id, applied);
    if first_sync {
        let v = vault_id.to_string();
        leptos::task::spawn_local(async move { crate::actions::forget_erased(&v).await });
        // Its public notes; ours checked now that we have caught up.
        if step(|c| super::shares::is_member(c, vault_id)) {
            leptos::task::spawn_local(super::public::load(vault_id.to_string()));
        }
    }
    // Caught up: files of the quick notes no note links to go.
    if step(|c| c.is_quick_notes(vault_id)) {
        leptos::task::spawn_local(crate::quick::drop_unlinked_files());
    }
    if rolled_back {
        ui().warning.set(Some(
            format!("The server's copy of a vault is older than what {} saw before (restored backup or a server problem). Your local changes are being re-sent.", crate::desktop::here()),
        ));
    }
}

/// A vault's content became available: show it.
pub(super) fn show_loaded(c: &Core, vault_id: &str) {
    publish_vaults(c);
    let ui = ui();
    if ui.route.get_untracked().vault() == Some(vault_id) {
        ui.tree_rev.update(|v| *v += 1);
        ui.content_rev.update(|v| *v += 1);
    }
}

/// Updates left unsent by earlier page loads or other tabs (closed while
/// offline, or before they were sent): apply them locally (they are ours)
/// and send them again, saying so only for those saved while offline.
/// Another tab still sending the same updates is harmless: the server keeps
/// one copy per update id. Their storage keys are removed once everything
/// in them is stored under this page's key. Returns what was applied (for
/// [`after_apply`]).
pub(super) fn restore_stored_pending(c: &mut Core, vault_id: &str) -> engine::Applied {
    let uid = c.user_id.clone();
    let mut applied = engine::Applied::default();
    let stored = storage::all_pending(&uid, vault_id);
    if stored.is_empty() {
        return applied;
    }
    let mut adopted = 0;
    // Some were saved while that page had no connection, not only on their
    // way when it was closed (say reloaded right after typing).
    let mut offline = false;
    let mut done_keys = Vec::new();
    {
        let Some(r) = c.replicas.get_mut(vault_id) else {
            return applied;
        };
        for (key, page) in stored {
            // This page's own: what it hasn't sent is in `pending`, the rest
            // was stored meanwhile (a vault written to before its first
            // catch-up ended, say a brand-new one).
            if storage::is_own_pending_key(&uid, vault_id, &key) {
                continue;
            }
            let mut complete = true;
            for p in page.updates {
                if r.pending
                    .iter()
                    .any(|x| x.client_update_id == p.client_update_id)
                {
                    continue;
                }
                match r.decrypt_object(Purpose::Update, &p.object_id, &p.payload) {
                    Ok(plain) => {
                        adopted += 1;
                        offline |= page.offline;
                        if let Some(note) = notekpr_core::protocol::comments_note(&p.object_id) {
                            // Shown again, marked as not stored yet.
                            let pending = engine::Pending {
                                client_update_id: p.client_update_id.clone(),
                                object_id: p.object_id.clone(),
                                update: plain.clone(),
                            };
                            let _ = r.restore_pending_comment(&pending);
                            applied.comments.insert(note.to_string());
                        } else if p.object_id == INDEX_OBJECT_ID {
                            let _ = r.index.apply_update(&plain);
                            applied.index_changed = true;
                        } else {
                            let _ = r
                                .notes
                                .entry(p.object_id.clone())
                                .or_default()
                                .apply_update(&plain);
                            applied.objects.insert(p.object_id.clone());
                        }
                        r.pending.push(engine::Pending {
                            client_update_id: p.client_update_id,
                            object_id: p.object_id,
                            update: plain,
                        });
                    }
                    // Kept where it is (e.g. its key isn't loaded yet).
                    Err(_) => complete = false,
                }
            }
            if complete {
                done_keys.push(key);
            }
        }
    }
    if adopted == 0 && done_keys.is_empty() {
        return applied;
    }
    // Only after they are stored under this page's key.
    if persist_pending(c, vault_id) {
        for k in &done_keys {
            storage::remove_pending_key(k);
        }
    }
    if offline {
        info("Sending changes saved while offline.");
    }
    applied
}

/// Whether the connection to the server is lost (see [`Socket::lost`]).
fn connection_lost(c: &Core) -> bool {
    c.socket.as_ref().is_some_and(|s| s.lost())
}

/// The server needs a newer version of this page: stop syncing, and store
/// what isn't sent, for the reloaded page to send.
pub(super) fn outdated(c: &mut Core) {
    if let Some(s) = &c.socket {
        s.stop();
    }
    let unsent: Vec<String> = c
        .replicas
        .iter()
        .filter(|(v, r)| {
            !r.pending.is_empty() || c.outboxes.get(*v).is_some_and(|o| !o.held.is_empty())
        })
        .map(|(v, _)| v.clone())
        .collect();
    for v in unsent {
        persist_pending(c, &v);
    }
}

/// The connection is lost: what this page hasn't sent now waits for it.
/// Stored again marked so, for a page taking it over after this one is
/// closed.
fn store_pending_offline(c: &mut Core) {
    if !connection_lost(c) {
        return;
    }
    let unsent: Vec<String> = c
        .replicas
        .iter()
        .filter(|(v, r)| {
            !r.pending.is_empty() || c.outboxes.get(*v).is_some_and(|o| !o.held.is_empty())
        })
        .map(|(v, _)| v.clone())
        .collect();
    for v in unsent {
        persist_pending(c, &v);
    }
}

/// Send everything not acknowledged again (after a reconnect, new keys or a
/// refused push).
pub(super) fn resend_pending(c: &mut Core, vault_id: &str) {
    if let Some(o) = c.outboxes.get_mut(vault_id) {
        o.connection_reset();
    }
    send_planned(c, vault_id);
}

/// Send what the sync engine plans for a vault. What can't be handed to the
/// socket (it is closed) is planned again later — and merged with later
/// edits meanwhile.
pub(super) fn send_planned(c: &mut Core, vault_id: &str) {
    // The server would refuse it: wait until it says it accepts changes,
    // or that the vault has room, or until it said it holds them back.
    if c.read_only.is_some() || c.full.contains(vault_id) || c.held.is_some() {
        update_pending_count(c);
        return;
    }
    let limits = limits();
    let mut plan = {
        let Some(r) = c.replicas.get_mut(vault_id) else {
            return;
        };
        let o = c.outboxes.entry(vault_id.to_string()).or_default();
        o.plan(r, &limits)
    };
    // Every change carries its author's signature.
    if let Some(a) = &c.account {
        notekpr_sync::members::sign_pushes(a, vault_id, &mut plan.pushes);
    }
    if !plan.held.is_empty() {
        report_held(c, vault_id, &plan.held);
    }
    let register: Vec<notekpr_sync::NewKey> = plan
        .register
        .into_iter()
        .filter(|k| {
            c.registering
                .insert((vault_id.to_string(), k.object_id.clone()))
        })
        .collect();
    if !register.is_empty() {
        leptos::task::spawn_local(register_keys(vault_id.to_string(), register));
    }
    for updates in plan.pushes {
        let ids: Vec<String> = updates.iter().map(|u| u.client_update_id.clone()).collect();
        let sent = send(
            c,
            &ClientMessage::Push {
                vault_id: vault_id.to_string(),
                updates,
            },
        );
        if !sent && let Some(o) = c.outboxes.get_mut(vault_id) {
            o.not_sent(&ids);
        }
    }
    carry(c, vault_id);
    update_pending_count(c);
}

/// Changes held back as too large go out in snapshots of their notes, which
/// carry them to everyone (`notekpr_sync::carrier_now`). One per note
/// at a time, and within the server's snapshot cooldown.
fn carry(c: &mut Core, vault_id: &str) {
    if c.held.is_some() {
        return;
    }
    let candidates = c
        .outboxes
        .get(vault_id)
        .map(|o| o.carry_candidates())
        .unwrap_or_default();
    for object_id in candidates {
        let key = (vault_id.to_string(), object_id.clone());
        if c.snapshotting.contains(&key)
            || c.last_snapshot
                .get(&key)
                .is_some_and(|t| util::now_ms() - t < SNAPSHOT_COOLDOWN_MS)
        {
            continue;
        }
        let carrier = (|| {
            let r = c.replicas.get(vault_id)?;
            // A note shared with us: once it has caught up.
            let note_synced = c.shares.get(&key).is_some_and(|s| s.synced);
            let o = c.outboxes.get(vault_id)?;
            let mut carrier = notekpr_sync::carrier_now(r, o, &object_id, note_synced, &limits())?;
            notekpr_sync::members::sign_snapshot(
                c.account.as_ref()?,
                vault_id,
                &object_id,
                &mut carrier.request,
            );
            Some(carrier)
        })();
        let Some(carrier) = carrier else { continue };
        c.snapshotting.insert(key.clone());
        let v = vault_id.to_string();
        leptos::task::spawn_local(async move {
            let res = api::post::<_, SnapshotInfo>(
                &format!("/vaults/{v}/objects/{object_id}/snapshots"),
                &carrier.request,
            )
            .await;
            let again =
                matches!(&res, Err(e) if e.status == 0 || e.status == 429 || e.status >= 500);
            step(|c| {
                c.snapshotting.remove(&key);
                // The server's cooldown counts either way.
                c.last_snapshot.insert(key.clone(), util::now_ms());
                if res.is_ok() {
                    if let (Some(o), Some(r)) = (c.outboxes.get_mut(&v), c.replicas.get_mut(&v)) {
                        o.carried(&carrier.held);
                        r.snapshot_created(&object_id);
                    }
                    persist_pending(c, &v);
                    update_pending_count(c);
                }
            });
            // Offline or too soon: once the cooldown is over.
            if again {
                util::set_timeout(SNAPSHOT_COOLDOWN_MS as i32 + 1_000, move || {
                    step(|c| carry(c, &v))
                });
            }
        });
    }
}

/// Whether `object_id` is a drawing (as its vault's index says).
fn is_drawing(c: &Core, vault_id: &str, object_id: &str) -> bool {
    c.replicas
        .get(vault_id)
        .is_some_and(|r| r.object_kind(object_id) == ObjectKind::Drawing)
}

/// There may be room for new drawings again (one was deleted for good, or a
/// limit changed): those waiting in any vault are sent again. Quick notes
/// wait for their own (`crate::quick`).
pub(super) fn room_freed(c: &mut Core) {
    let vaults: Vec<String> = c
        .outboxes
        .keys()
        .filter(|v| !c.is_quick_notes(v))
        .cloned()
        .collect();
    for v in vaults {
        let (Some(r), Some(o)) = (c.replicas.get_mut(&v), c.outboxes.get_mut(&v)) else {
            continue;
        };
        if o.room_freed(r) > 0 {
            persist_pending(c, &v);
            send_planned(c, &v);
        }
    }
}

/// Give a note created here its own key, registered before any of its
/// content is sent (so none of it is ever under the vault key).
pub fn new_note_key(c: &mut Core, vault_id: &str, object_id: &str, title: &str) {
    let Some(r) = c.replicas.get_mut(vault_id) else {
        return;
    };
    let o = c.outboxes.entry(vault_id.to_string()).or_default();
    if o.new_document_key(r, object_id, title) {
        persist_new_keys(c, vault_id, &[]);
    }
}

/// Store the vault's unregistered note keys under this page's key (and drop
/// the other pages' entries in `adopted`, now kept here).
pub fn persist_new_keys(c: &Core, vault_id: &str, adopted: &[String]) {
    let keys = c
        .outboxes
        .get(vault_id)
        .map(|o| o.new_keys.clone())
        .unwrap_or_default();
    storage::set_new_keys(&c.user_id, vault_id, &keys, adopted);
}

/// Take over the unregistered note keys stored by earlier page loads or
/// other tabs (before restoring the copies of unsent changes that need them).
/// Returns the storage keys taken over.
pub(super) fn adopt_stored_new_keys(c: &mut Core, vault_id: &str) -> Vec<String> {
    let stored = storage::all_new_keys(&c.user_id, vault_id);
    let o = c.outboxes.entry(vault_id.to_string()).or_default();
    let mut adopted = Vec::new();
    for (key, keys) in stored {
        for k in keys {
            if !o.new_keys.iter().any(|x| x.object_id == k.object_id) {
                o.new_keys.push(k);
            }
        }
        adopted.push(key);
    }
    adopted
}

/// Register new notes' keys, then send their content.
async fn register_keys(vault_id: String, keys: Vec<notekpr_sync::NewKey>) {
    let mut decided = false;
    let mut keys = keys.into_iter();
    while let Some(k) = keys.next() {
        let path = format!("/vaults/{vault_id}/objects/{}/key", k.object_id);
        match api::put::<_, ()>(&path, &k.update).await {
            Ok(()) => {
                decided = true;
                step(|c| {
                    if let Some(o) = c.outboxes.get_mut(&vault_id) {
                        o.key_registered(&k.object_id);
                    }
                })
            }
            // Offline or a server problem: tried again with a later plan
            // (the next edit or reconnect).
            Err(e) if e.status == 0 || e.status >= 500 => {}
            // Held back for a while (too many at once, the daily allowance
            // used up, suspended): this one and the rest of the batch wait
            // for a later plan (the end of the hold, the next edit).
            Err(e) if e.status == 429 => {
                step(|c| {
                    for k in std::iter::once(k).chain(keys.by_ref()) {
                        c.registering.remove(&(vault_id.clone(), k.object_id));
                    }
                });
                break;
            }
            // The quick notes are full, or the drawings: the note or
            // drawing stays on this device until there's room.
            Err(e)
                if e.code == ERROR_LIMIT_REACHED
                    && (k.update.kind == ObjectKind::Drawing
                        || step(|c| c.is_quick_notes(&vault_id))) =>
            {
                step(|c| {
                    if let Some(o) = c.outboxes.get_mut(&vault_id) {
                        o.key_without_room(&k.object_id);
                    }
                });
                let what = if k.update.kind == ObjectKind::Drawing {
                    "drawing"
                } else {
                    "quick note"
                };
                error(format!(
                    "{} The new {what} stays on this device until then.",
                    e.message
                ));
            }
            // Wrapped under a replaced vault key (412), or refused; perhaps it
            // is registered and the answer got lost: fresh keys show
            // (`Outbox::keys_reloaded`).
            Err(e) => {
                decided = true;
                super::reload_vault_keys(vault_id.clone()).await;
                step(|c| {
                    let (Some(r), Some(o)) =
                        (c.replicas.get_mut(&vault_id), c.outboxes.get_mut(&vault_id))
                    else {
                        return;
                    };
                    if o.waits_for_key(&k.object_id) {
                        util::warn(&format!("a new note's key was refused: {}", e.message));
                        o.key_refused(r, &k.object_id);
                    }
                });
            }
        }
        step(|c| {
            c.registering
                .remove(&(vault_id.clone(), k.object_id.clone()))
        });
    }
    if decided {
        step(|c| {
            persist_new_keys(c, &vault_id, &[]);
            persist_pending(c, &vault_id);
            send_planned(c, &vault_id);
        });
    }
}

/// The server's limit for one update (from `/info`).
pub fn max_update_bytes() -> usize {
    ui().server
        .get_untracked()
        .map(|s| s.max_update_bytes as usize)
        .unwrap_or(notekpr_sync::Limits::DEFAULT_MAX_UPDATE)
}

/// The server's limits as far as known.
pub fn limits() -> notekpr_sync::Limits {
    let snapshot = ui()
        .server
        .with_untracked(|s| s.as_ref().map(|s| s.max_snapshot_bytes))
        .unwrap_or(0);
    notekpr_sync::Limits::new(max_update_bytes()).with_snapshot(snapshot as usize)
}

/// Tell the user (once per update) about changes held back: too large, or
/// new quick notes or drawings without room.
pub(super) fn report_held(c: &Core, vault_id: &str, held: &[notekpr_sync::Held]) {
    let (no_room, held): (Vec<&notekpr_sync::Held>, Vec<&notekpr_sync::Held>) = held
        .iter()
        .partition(|h| h.reason == notekpr_sync::HoldReason::NoRoom);
    let drawings = no_room
        .iter()
        .any(|h| is_drawing(c, vault_id, &h.object_id));
    if drawings {
        error(
            "The vault's owner has as many drawings as they may: new drawings stay on this \
             device until one is deleted for good.",
        );
    } else if !no_room.is_empty() {
        let limit = c
            .vault_infos
            .get(vault_id)
            .map(|i| i.note_limit)
            .unwrap_or_default();
        error(format!(
            "{} New quick notes stay on this device until then.",
            notekpr_core::quick::full_message(limit)
        ));
    }
    let Some(biggest) = held.iter().max_by_key(|h| h.bytes) else {
        return;
    };
    let title = c
        .replicas
        .get(vault_id)
        .and_then(|r| r.index.get(&biggest.object_id))
        .map(|e| e.title().to_string())
        .or_else(|| {
            c.shares
                .get(&(vault_id.to_string(), biggest.object_id.clone()))
                .map(|s| s.title.clone())
        });
    let what = match title {
        Some(t) => format!("A change to “{t}”"),
        None => "A change".to_string(),
    };
    util::warn(&format!(
        "holding back {} update(s) the server can't store",
        held.len()
    ));
    let size = if biggest.bytes > 0 {
        format!("{}; ", util::human_bytes(biggest.bytes as u64))
    } else {
        String::new()
    };
    error(format!(
        "{what} is too large to sync ({size}the server accepts {} at a time). It is kept on this device only.",
        util::human_bytes(max_update_bytes() as u64)
    ));
}

/// The server refused a push as too large: its limit may have gone down
/// since we asked. Refresh it and re-send what still fits.
pub(super) async fn on_too_large(vault_id: String) {
    let before = max_update_bytes();
    if let Ok(info) = api::get::<ServerInfo>("/info").await {
        ui().server.set(Some(info));
    }
    if max_update_bytes() < before {
        step(|c| resend_pending(c, &vault_id));
    } else {
        error("The server refused some changes as too large; they are kept on this device.");
    }
}

/// Bytes of local changes of a vault not handed to the server yet.
pub fn outbox_bytes(c: &Core, vault_id: &str) -> usize {
    let Some(r) = c.replicas.get(vault_id) else {
        return 0;
    };
    c.outboxes.get(vault_id).map_or_else(
        || r.pending.iter().map(|p| p.update.len()).sum(),
        |o| o.unsent_bytes(r),
    )
}

/// A vault event from the server (an edge).
pub(super) fn on_vault_event(vault_id: String, event: VaultEventKind) {
    match event {
        // (An event from a newer release: the vault is reloaded.)
        VaultEventKind::KeyRotated
        | VaultEventKind::MetaChanged
        | VaultEventKind::RoleChanged
        | VaultEventKind::MembersChanged
        | VaultEventKind::Other => {
            if event == VaultEventKind::MembersChanged {
                // Who may be mentioned there: asked again when needed.
                step(|c| c.mention_people.remove(&vault_id));
            }
            leptos::task::spawn_local(async move {
                // From the list rather than `/vaults/{id}`: someone just removed
                // may get this before their `AccessRevoked`, and is handled by that.
                let Ok(infos) = api::get::<Vec<VaultInfo>>("/vaults").await else {
                    return;
                };
                if let Some(info) = infos.into_iter().find(|i| i.id == vault_id) {
                    let owner = info.role == Role::Owner;
                    load_vault(info).await;
                    step(|c| publish_vaults(c));
                    if owner && event == VaultEventKind::MembersChanged {
                        crate::actions::grant_missing_keys(&vault_id).await;
                    }
                    // Links end with their maker's ownership.
                    super::public::load(vault_id).await;
                }
            });
        }
        VaultEventKind::Deleted | VaultEventKind::AccessRevoked => {
            let name = step(|c| {
                let name = c.replicas.get(&vault_id).map(|r| r.meta.name.clone());
                drop_vault(c, &vault_id);
                publish_vaults(c);
                name
            });
            if let Some(n) = name {
                info(if event == VaultEventKind::Deleted {
                    format!("Vault “{n}” was deleted.")
                } else {
                    format!("You no longer have access to “{n}”.")
                });
            }
        }
    }
}

/// How often index changes that arrive show (ms): the tree, links.
const INDEX_CHANGES_MS: i32 = 200;

/// React to newly applied content: refresh the tree, the open note, panels.
/// An edge: it pushes the content into the open editor, so it runs after
/// the step that applied it, never inside one.
pub fn after_apply(vault_id: &str, applied: engine::Applied) {
    if applied.is_empty() {
        return;
    }
    for o in &applied.restored {
        leptos::task::spawn_local(fetch_restored(vault_id.to_string(), o.clone()));
    }
    let ui = ui();
    let (content, index, open, library) = step(|c| {
        crate::cache::note_applied(c, vault_id, &applied);
        let notes: Vec<String> = applied.objects.iter().cloned().collect();
        super::public::changed(
            c,
            vault_id,
            &notes,
            applied.index_changed || !applied.purged.is_empty(),
        );
        let open = c
            .editor
            .as_ref()
            .filter(|(v, _, _)| v == vault_id)
            .map(|(v, n, e)| {
                let text = applied
                    .objects
                    .contains(n)
                    .then(|| c.replicas.get(v).map(|r| r.note_text(n)))
                    .flatten();
                (n.clone(), e.clone(), text, is_member(c, v))
            });
        let library = applied.index_changed && c.is_quick_notes(vault_id);
        (
            c.content_debounce.clone(),
            c.index_changes.clone(),
            open,
            library,
        )
    });
    if library {
        ui.library_rev.update(|n| *n += 1);
    }
    let current = ui.route.get_untracked();
    let shown =
        current.vault() == Some(vault_id) || current.shared().is_some_and(|(v, _)| v == vault_id);
    let index_changed = applied.index_changed || !applied.purged.is_empty();
    if shown && (index_changed || !applied.objects.is_empty()) {
        content.run(250, move || ui.content_rev.update(|v| *v += 1));
    }
    // The tree, and the open note's links (their targets may have appeared
    // or gone): worked out again once per interval while changes keep
    // arriving — an import brings thousands, one by one.
    if index_changed && (shown || open.is_some()) {
        index.run(INDEX_CHANGES_MS, move || {
            ui.tree_rev.update(|v| *v += 1);
            if let Some(ed) = step(|c| c.editor.as_ref().map(|(_, _, e)| e.clone())) {
                ed.refresh();
            }
        });
    }
    let comments_changed = !applied.comments.is_empty();
    // Push remote content into the open editor.
    if let Some((n, ed, text, member)) = open {
        if let Some(t) = text {
            ed.set_text(t, false);
        }
        if applied.purged.contains(&n) {
            info("This note was permanently deleted by someone else.");
            navigate(if member {
                Route::Vault(vault_id.to_string())
            } else {
                Route::Home
            });
        }
    }
    if comments_changed {
        ui.comments_rev.update(|n| *n += 1);
        super::announce_mentions();
    }
}

/// Deleting a note for good was undone: fetch its changes from the start
/// and apply them (an edge). Until then the vault's cursor stays before the
/// undo, so a reload or reconnect delivers it again and this is retried.
async fn fetch_restored(vault_id: String, object_id: String) {
    let mut since = 0;
    let mut snapshots = true;
    loop {
        let path = format!(
            "/vaults/{vault_id}/objects/{object_id}/changes?since={since}&snapshots={snapshots}"
        );
        let page = match api::get::<ChangesResponse>(&path).await {
            Ok(p) => p,
            // Deleted again, or no longer ours to read: nothing to wait for.
            Err(e) if e.status == 404 => break,
            Err(_) => {
                util::sleep(5000).await;
                let waiting = step(|c| {
                    c.replicas
                        .get(&vault_id)
                        .is_some_and(|r| r.restoring.values().any(|o| *o == object_id))
                });
                if !waiting {
                    return;
                }
                continue;
            }
        };
        let applied = step(|c| {
            let r = c.replicas.get_mut(&vault_id)?;
            let (applied, errors) = r.apply_restored(&object_id, &page);
            if !errors.is_empty() {
                util::warn(&format!(
                    "{} items of a restored note could not be decrypted",
                    errors.len()
                ));
            }
            if r.needs_keys() {
                keys_missing(c, &vault_id);
            }
            Some(applied)
        });
        if let Some(a) = applied {
            after_apply(&vault_id, a);
        }
        if !page.has_more {
            break;
        }
        since = page.next_since;
        snapshots = false;
    }
    step(|c| {
        if let Some(r) = c.replicas.get_mut(&vault_id) {
            r.restored(&object_id);
        }
        crate::cache::schedule(c);
    });
}

// ------------------------------------------------------------------ local edits

/// Record a local CRDT update and schedule sending it.
pub fn local_update(c: &mut Core, vault_id: &str, object_id: &str, update: Vec<u8>) {
    let Some(r) = c.replicas.get_mut(vault_id) else {
        return;
    };
    if let Err(e) = r.local_change(object_id, update) {
        util::warn(&format!("encrypting update failed: {e}"));
        return;
    }
    crate::cache::note_local(c, vault_id, object_id);
    super::public::changed(
        c,
        vault_id,
        &[object_id.to_string()],
        object_id == notekpr_core::protocol::INDEX_OBJECT_ID,
    );
    schedule_flush(c);
}

/// Send soon (edits come in bursts).
pub fn schedule_flush(c: &mut Core) {
    c.flush.run(120, || step(flush_now));
    update_pending_count(c);
}

pub fn flush_now(c: &mut Core) {
    let vaults: Vec<String> = c
        .replicas
        .iter()
        .filter(|(_, r)| !r.pending.is_empty())
        .map(|(v, _)| v.clone())
        .collect();
    for v in vaults {
        send_planned(c, &v);
        persist_pending(c, &v);
    }
    update_pending_count(c);
}

/// Store this page's unsent updates of a vault; false if that failed.
pub(super) fn persist_pending(c: &mut Core, vault_id: &str) -> bool {
    let uid = c.user_id.clone();
    let previous = storage::pending(&uid, vault_id);
    let copies = c.replicas.get(vault_id).map(|r| {
        let empty = notekpr_sync::Outbox::default();
        let o = c.outboxes.get(vault_id).unwrap_or(&empty);
        notekpr_sync::stored_copies(r, o, &previous.updates)
    });
    let ups = match copies {
        // The replica is gone (e.g. the last note shared with us from this vault).
        None => return storage::set_pending(&uid, vault_id, &[], false).is_ok(),
        // Never replace stored changes with nothing because of an error.
        Some(None) => {
            util::warn("unsent updates could not be encrypted; keeping the stored copies");
            return false;
        }
        Some(Some(ups)) => ups,
    };
    // Saved without a connection now, or before and still not sent.
    let offline = connection_lost(c)
        || (previous.offline && {
            let before: HashSet<&str> = previous
                .updates
                .iter()
                .map(|p| p.client_update_id.as_str())
                .collect();
            ups.iter()
                .any(|u| before.contains(u.client_update_id.as_str()))
        });
    if let Err(e) = storage::set_pending(&uid, vault_id, &ups, offline) {
        util::warn(&format!("could not store unsent changes: {e}"));
        storage_full(c);
        return false;
    }
    true
}

/// Tell the user (at most once a minute) that unsent changes can't be kept.
pub(super) fn storage_full(c: &mut Core) {
    let now = now_ms();
    if std::mem::replace(&mut c.storage_warned_at, now) > now - 60_000 {
        return;
    }
    error(if crate::desktop::is_desktop() {
        "This computer's storage is full, so changes that are not synced yet would be lost if you quit notekpr. Stay online until they are synced."
    } else {
        "This browser's storage is full, so changes that are not synced yet would be lost if you close or reload this tab. Stay online until they are synced."
    });
}

/// Replace a note's text through its CRDT (diffing against the current
/// text) and queue the change, split into updates small enough for the
/// server. Returns how many updates were made (0: unchanged or no such note).
pub fn set_note_text(c: &mut Core, vault: &str, note: &str, text: &str) -> usize {
    let budget = limits().edit_budget();
    let Some(n) = c
        .replicas
        .get_mut(vault)
        .and_then(|r| r.notes.get_mut(note))
    else {
        return 0;
    };
    let ups = notekpr_sync::edits::set_text(n, text, budget);
    let count = ups.len();
    for u in ups {
        local_update(c, vault, note, u);
    }
    count
}

/// Makes a drawing's content `scene` (changed elements only), in updates
/// within the server's limit. Returns how many.
pub fn set_drawing(
    c: &mut Core,
    vault: &str,
    id: &str,
    scene: &notekpr_draw::scene::Scene,
) -> usize {
    let budget = limits().edit_budget();
    let Some(d) = c.replicas.get_mut(vault).and_then(|r| r.notes.get_mut(id)) else {
        return 0;
    };
    let ups = d.drawing().set_scene_split(scene, budget);
    let count = ups.len();
    for u in ups {
        local_update(c, vault, id, u);
    }
    count
}

pub(super) fn update_pending_count(c: &Core) {
    ui().pending.set(c.pending_count());
}

/// Index "modified" timestamps, throttled per note.
pub fn touch(c: &mut Core, vault_id: &str, note_id: &str, size: usize) {
    let key = (vault_id.to_string(), note_id.to_string());
    let now = now_ms();
    let last = c.last_touch.get(&key).copied().unwrap_or(0);
    if now - last > 30_000 {
        c.last_touch.insert(key.clone(), now);
        // People a single note is shared with can't see (or change) the vault index.
        let up = c
            .replicas
            .get(vault_id)
            .filter(|r| r.member)
            .and_then(|r| r.index.touch(note_id, now, Some(size as u64)));
        if let Some(u) = up {
            local_update(c, vault_id, INDEX_OBJECT_ID, u);
        }
    }
    c.dirty.insert(key);
}

/// Compact objects with long update logs (and give history a revision).
pub fn maybe_compact(c: &mut Core, vault_id: &str) {
    let candidates = c
        .replicas
        .get(vault_id)
        .map(|r| r.compaction_candidates())
        .unwrap_or_default();
    for o in candidates {
        snapshot(c, vault_id, &o);
    }
}

/// The server's default snapshot cooldown (`snapshot_cooldown_secs`; a
/// longer one only makes a snapshot wait for the next try).
const SNAPSHOT_COOLDOWN_MS: i64 = 30_000;

/// Store a snapshot of a note (in the background).
pub fn snapshot(c: &mut Core, vault_id: &str, object_id: &str) {
    if c.read_only.is_some() || c.full.contains(vault_id) || c.held.is_some() {
        return;
    }
    let key = (vault_id.to_string(), object_id.to_string());
    let Some(action) = snapshot_action(c, vault_id, object_id) else {
        return;
    };
    c.snapshotting.insert(key.clone());
    let (vault_id, object_id) = key.clone();
    leptos::task::spawn_local(async move {
        // Jitter so several clients don't compact the same object at once.
        util::sleep((js_sys::Math::random() * 1500.0) as i32).await;
        let (res, ring) = match action {
            SnapshotAction::Snapshot(req) => (
                api::post::<_, SnapshotInfo>(
                    &format!("/vaults/{vault_id}/objects/{object_id}/snapshots"),
                    &req,
                )
                .await
                .map(|_| ()),
                None,
            ),
            // An older note moves to its own key, with this snapshot under it.
            SnapshotAction::AdoptKey { ring, update } => (
                api::put::<_, ()>(
                    &format!("/vaults/{vault_id}/objects/{object_id}/key"),
                    &update,
                )
                .await,
                Some(ring),
            ),
        };
        let adopted = ring.is_some();
        let refused = matches!(&res, Err(e) if e.status == 409 || e.status == 412);
        step(|c| {
            c.snapshotting.remove(&key);
            if res.is_ok() {
                c.last_snapshot.insert(key.clone(), util::now_ms());
                c.dirty.remove(&key);
                if let Some(rep) = c.replicas.get_mut(&vault_id) {
                    if let Some(ring) = ring {
                        rep.doc_keys.insert(object_id.clone(), ring);
                    }
                    rep.snapshot_created(&object_id);
                }
            }
        });
        // Someone else gave it a key, or changes arrived meanwhile.
        if adopted && refused {
            super::reload_vault_keys(vault_id).await;
        }
    });
}

/// What storing a snapshot of a note means now, signed (`None`: not now —
/// one is being stored, the server's cooldown, or nothing to store).
fn snapshot_action(c: &Core, vault_id: &str, object_id: &str) -> Option<SnapshotAction> {
    let key = (vault_id.to_string(), object_id.to_string());
    // One at a time, and not again within the server's cooldown (it would
    // refuse it; the next trigger stores it).
    if c.snapshotting.contains(&key)
        || c.last_snapshot
            .get(&key)
            .is_some_and(|t| util::now_ms() - t < SNAPSHOT_COOLDOWN_MS)
    {
        return None;
    }
    let r = c.replicas.get(vault_id)?;
    // A note shared with us: once it has caught up, if we may write it.
    if !r.member {
        let s = c.shares.get(&key)?;
        if !s.synced || !s.info.role.can_write() {
            return None;
        }
    }
    let empty = notekpr_sync::Outbox::default();
    let o = c.outboxes.get(vault_id).unwrap_or(&empty);
    let account = c.account.as_ref()?;
    Some(
        match notekpr_sync::snapshot_action(r, o, object_id, !r.member)? {
            SnapshotAction::Snapshot(mut req) => {
                notekpr_sync::members::sign_snapshot(account, vault_id, object_id, &mut req);
                SnapshotAction::Snapshot(req)
            }
            SnapshotAction::AdoptKey { ring, mut update } => {
                notekpr_sync::members::sign_key_update(account, vault_id, object_id, &mut update);
                SnapshotAction::AdoptKey { ring, update }
            }
        },
    )
}

/// Called when leaving a note: store a revision if it was edited.
pub fn note_closed(c: &mut Core, vault_id: &str, note_id: &str) {
    flush_now(c);
    if c.dirty
        .contains(&(vault_id.to_string(), note_id.to_string()))
    {
        let (v, n) = (vault_id.to_string(), note_id.to_string());
        // Wait for acks so the snapshot can cover our own updates.
        util::set_timeout(2500, move || step(|c| snapshot(c, &v, &n)));
    }
}
