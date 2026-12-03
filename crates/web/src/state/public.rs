//! Public links (docs/protocol.md §5.7) in this app: which of a vault's
//! notes are public, making and ending links, and — for the links this
//! person made, whose keys only their own apps hold — keeping each copy
//! current: when the note changes, whoever changed it, a new copy goes up
//! once this app has caught up and sent its own changes.

use std::collections::BTreeMap;

use leptos::prelude::*;
use notekpr_core::protocol::{
    CreatePublicLink, PublicCopyResponse, PublicCopyUpdate, PublicLinkInfo, PublicLinksResponse,
};
use notekpr_core::public::{self as links, LinkKeys, PublicNote};

use super::{Core, step, ui};
use crate::{api, util};

/// How long after a change its copy goes up…
const PAUSE_MS: f64 = 3000.0;
/// …and, while changes keep coming, at most how long after the first.
const AT_MOST_MS: f64 = 30_000.0;
/// When something stood in the way (not caught up, changes not sent yet,
/// the server holding them), the next try.
const AGAIN_MS: f64 = 5000.0;
/// When the server refused it (public notes off, say), the next try.
const REFUSED_MS: f64 = 600_000.0;

/// Whether this app offers public links: the server allows them, and it
/// isn't the desktop app's server on this computer (nobody else reaches it).
pub fn offered() -> bool {
    !crate::desktop::this_computer() && ui().server.get_untracked().is_some_and(|s| s.public_notes)
}

/// The note's public link, as last listed.
pub fn link_of(c: &Core, vault: &str, note: &str) -> Option<PublicLinkInfo> {
    c.public
        .get(vault)?
        .iter()
        .find(|l| l.object_id == note)
        .cloned()
}

/// The note's public link, if this person made it (and its keys opened).
fn mine<'a>(c: &'a Core, vault: &str, note: &str) -> Option<(PublicLinkInfo, &'a LinkKeys)> {
    let l = link_of(c, vault, note)?;
    if l.created_by != c.user_id || c.prefs.public_links_off.contains(&l.id) {
        return None;
    }
    let keys = c.public_keys.get(&l.id)?;
    Some((l, keys))
}

/// Where the server is, as links name it.
fn origin() -> String {
    crate::desktop::server()
        .unwrap_or_else(|| util::window().location().origin().unwrap_or_default())
}

/// The whole link of a public note, if this person made it.
pub fn address(c: &Core, vault: &str, note: &str) -> Option<String> {
    mine(c, vault, note).map(|(_, k)| k.address(&origin()))
}

/// Load a vault's public notes, open the keys of the links this person
/// made and what their copies show now, and check them (an edge).
pub async fn load(vault: String) {
    let Ok(list) = api::get::<PublicLinksResponse>(&format!("/vaults/{vault}/public")).await else {
        return;
    };
    let ours = step(|c| {
        // Ours that ended (turned off by another owner, taken down): never
        // again, whatever the server says later.
        let before = c.public.insert(vault.clone(), list.links.clone());
        for l in before.unwrap_or_default() {
            if l.created_by == c.user_id && !list.links.iter().any(|n| n.id == l.id) {
                forget(c, &l.id);
            }
        }
        let mut ours = vec![];
        if let Some(acct) = c.account.clone() {
            for l in &list.links {
                if l.created_by != c.user_id || c.prefs.public_links_off.contains(&l.id) {
                    continue;
                }
                if !c.public_keys.contains_key(&l.id) {
                    let Some(env) = &l.key_envelope else { continue };
                    match LinkKeys::open(&acct, &c.user_id, &vault, &l.object_id, &l.id, env) {
                        Ok(k) => {
                            c.public_keys.insert(l.id.clone(), k);
                        }
                        // Not sealed by our account for this note: never used.
                        Err(_) => continue,
                    }
                }
                ours.push((l.id.clone(), l.object_id.clone(), l.updated_at.is_some()));
            }
        }
        ui().public_rev.update(|n| *n += 1);
        ours
    });
    for (id, note, has_copy) in ours {
        // (None yet: nothing to ask for.)
        let stored = match has_copy {
            true => api::get::<PublicCopyResponse>(&format!("/public/{id}"))
                .await
                .ok(),
            false => None,
        };
        step(|c| {
            let known = stored.and_then(|r| {
                c.public_keys
                    .get(&id)?
                    .reader()
                    .open_copy(&r.verify_key, &r.copy, &r.signature)
                    .ok()
            });
            match known {
                Some(n) => c.public_known.insert(id.clone(), n),
                None => c.public_known.remove(&id),
            };
            schedule(c, &vault, &note, AGAIN_MS);
        });
    }
}

/// Notes of `vault` changed (`notes`), or its index did (names, icons,
/// the trash): the copies of those of ours that are public are checked
/// soon.
pub fn changed(c: &mut Core, vault: &str, notes: &[String], index: bool) {
    let Some(list) = c.public.get(vault) else {
        return;
    };
    let ours: Vec<String> = list
        .iter()
        .filter(|l| l.created_by == c.user_id && (index || notes.contains(&l.object_id)))
        .map(|l| l.object_id.clone())
        .collect();
    for note in ours {
        schedule(c, vault, &note, PAUSE_MS);
    }
}

fn schedule(c: &mut Core, vault: &str, note: &str, after: f64) {
    let now = js_sys::Date::now();
    let e = c
        .public_due
        .entry((vault.to_string(), note.to_string()))
        .or_insert((now + after, now));
    e.0 = (now + after).min(e.1 + AT_MOST_MS);
    if !c.public_pump {
        c.public_pump = true;
        leptos::task::spawn_local(pump());
    }
}

/// Put up the copies that are due, once a second while any wait.
async fn pump() {
    loop {
        util::sleep(1000).await;
        let (due, done) = step(|c| {
            let now = js_sys::Date::now();
            let due: Vec<(String, String)> = c
                .public_due
                .iter()
                .filter(|(_, (at, _))| *at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            for k in &due {
                c.public_due.remove(k);
            }
            // Nothing left: the next change starts it again.
            let done = due.is_empty() && c.public_due.is_empty();
            if done {
                c.public_pump = false;
            }
            (due, done)
        });
        if done {
            return;
        }
        for (vault, note) in due {
            put_up(vault, note).await;
        }
    }
}

/// What putting up a copy needs, taken from the state at once.
struct Job {
    id: String,
    keys: LinkKeys,
    plan: links::Plan,
    covers_seq: i64,
    /// Attachment → the file stored for it already.
    stored: BTreeMap<String, String>,
    known: Option<PublicNote>,
}

enum Next {
    Job(Box<Job>),
    Later,
    Nothing,
}

/// Put up a new copy of `note` if the stored one no longer shows it.
async fn put_up(vault: String, note: String) {
    let next = step(|c| {
        let Some((l, keys)) = mine(c, &vault, &note) else {
            return Next::Nothing;
        };
        let Some(r) = c.replicas.get(&vault) else {
            return Next::Nothing;
        };
        // Caught up, our changes to it sent, and the server taking them.
        if !c.synced.contains(&vault)
            || r.pending.iter().any(|p| p.object_id == note)
            || c.read_only.is_some()
            || c.held.is_some()
            || c.full.contains(&vault)
        {
            return Next::Later;
        }
        let Some(plan) = links::plan(r, &note) else {
            return Next::Nothing;
        };
        let known = c.public_known.get(&l.id).cloned();
        let on_server = l.files.clone().unwrap_or_default();
        let stored = known
            .as_ref()
            .map(|k| k.files_by_attachment())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, f)| on_server.contains(f))
            .collect();
        Next::Job(Box::new(Job {
            id: l.id,
            keys: keys.clone(),
            plan,
            covers_seq: r.seq,
            stored,
            known,
        }))
    });
    let job = match next {
        Next::Job(j) => j,
        Next::Later => {
            step(|c| schedule(c, &vault, &note, AGAIN_MS));
            return;
        }
        Next::Nothing => return,
    };
    let mut file_of = job.stored.clone();
    for f in job.plan.files() {
        if file_of.contains_key(&f.attachment) {
            continue;
        }
        let Some(bytes) = crate::actions::attachment_bytes(&vault, &f.attachment).await else {
            step(|c| schedule(c, &vault, &note, AGAIN_MS * 6.0));
            return;
        };
        let (fid, ct) = job.keys.seal_file(&bytes);
        if api::put_bytes(&format!("/public/{}/files/{fid}", job.id), &ct)
            .await
            .is_err()
        {
            step(|c| schedule(c, &vault, &note, AGAIN_MS * 6.0));
            return;
        }
        file_of.insert(f.attachment.clone(), fid);
    }
    let Some(copy) = job.plan.finish(&file_of, js_sys::Date::now() as i64) else {
        return;
    };
    let files: Vec<String> = copy.files.keys().cloned().collect();
    if job.known.as_ref().is_some_and(|k| k.same_as(&copy)) {
        return;
    }
    // Turned off meanwhile (here, or as the synced settings say): never again.
    if step(|c| c.prefs.public_links_off.contains(&job.id) || !c.public_keys.contains_key(&job.id))
    {
        return;
    }
    let sealed = job.keys.seal_copy(&copy);
    let req = PublicCopyUpdate {
        copy: sealed.copy,
        signature: sealed.signature,
        files: files.clone(),
        covers_seq: job.covers_seq,
    };
    match api::put::<_, ()>(&format!("/public/{}/copy", job.id), &req).await {
        Ok(()) => step(|c| {
            c.public_known.insert(job.id.clone(), copy);
            if let Some(l) = c
                .public
                .get_mut(&vault)
                .and_then(|list| list.iter_mut().find(|l| l.id == job.id))
            {
                l.files = Some(files);
                l.updated_at = Some(js_sys::Date::now() as i64);
                l.covers_seq = Some(job.covers_seq);
            }
            ui().public_rev.update(|n| *n += 1);
        }),
        // A copy covering more is stored, files went, or the link ended:
        // what the server has now, then (if it is still ours) again.
        Err(e) if matches!(e.status, 404 | 409) => leptos::task::spawn_local(load(vault)),
        // Refused (public notes off, no longer an owner): much later.
        Err(e) if e.status == 403 => step(|c| schedule(c, &vault, &note, REFUSED_MS)),
        Err(_) => step(|c| schedule(c, &vault, &note, AGAIN_MS * 6.0)),
    }
}

/// Make `note` public: a new link, its keys sealed for this person, and
/// its first copy at once. Returns the link.
pub async fn make_public(vault: &str, note: &str) -> Result<String, String> {
    let made = step(|c| {
        let acct = c.account.as_ref()?;
        let keys = LinkKeys::generate();
        let req = CreatePublicLink {
            id: keys.id(),
            verify_key: keys.verify_key().to_vec(),
            key_envelope: keys.seal(acct, &c.user_id, vault, note),
        };
        Some((keys, req))
    });
    let Some((keys, req)) = made else {
        return Err("Your keys aren't unlocked on this device.".into());
    };
    let info: PublicLinkInfo = api::post(&format!("/vaults/{vault}/objects/{note}/public"), &req)
        .await
        .map_err(|e| e.message)?;
    let address = keys.address(&origin());
    let id = info.id.clone();
    step(|c| {
        c.public_keys.insert(info.id.clone(), keys);
        let list = c.public.entry(vault.to_string()).or_default();
        list.retain(|l| l.object_id != note);
        list.push(info);
        ui().public_rev.update(|n| *n += 1);
    });
    // Its first copy now, so the link works once it is handed out (else as
    // soon as it can go).
    put_up(vault.to_string(), note.to_string()).await;
    step(|c| {
        if !c.public_known.contains_key(&id) {
            schedule(c, vault, note, 0.0);
        }
    });
    Ok(address)
}

/// Turn a note's public link off (any owner). Our apps never use it again.
pub async fn turn_off(vault: &str, note: &str) -> Result<(), String> {
    let id = step(|c| link_of(c, vault, note).map(|l| l.id));
    api::delete(&format!("/vaults/{vault}/objects/{note}/public"))
        .await
        .map_err(|e| e.message)?;
    step(|c| {
        if let Some(id) = &id {
            forget(c, id);
        }
        if let Some(list) = c.public.get_mut(vault) {
            list.retain(|l| l.object_id != note);
        }
        ui().public_rev.update(|n| *n += 1);
    });
    Ok(())
}

/// Never use the link `id` again, on any of this person's devices (their
/// synced settings keep its id).
fn forget(c: &mut Core, id: &str) {
    c.public_keys.remove(id);
    c.public_known.remove(id);
    if !c.prefs.public_links_off.iter().any(|x| x == id) {
        c.prefs.public_links_off.push(id.to_string());
        super::prefs::save_prefs(c);
    }
}
