//! Public links (docs/protocol.md §5.7): making and ending them
//! (`notekpr publish`, `unpublish`, `public-notes`), and — for the links
//! this person made, whose keys only their own apps hold — keeping each
//! copy current: whenever the note changes, whoever changed it, a new copy
//! goes up once this app has caught up and sent its own changes. The sync
//! daemon does it as changes come ([`Keeper`] in the [`Hub`]); a one-shot
//! command does it before it ends.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use notekpr_core::protocol::{
    CreatePublicLink, PublicCopyResponse, PublicCopyUpdate, PublicLinkInfo, PublicLinksResponse,
};
use notekpr_core::public::{self as links, LinkKeys, PublicNote};

use crate::hub::Hub;
use crate::session::{Session, SharedVault};

/// How long after a change its copy goes up…
const PAUSE: Duration = Duration::from_secs(3);
/// …and, while changes keep coming, at most how long after the first.
const AT_MOST: Duration = Duration::from_secs(30);
/// When something stood in the way (changes not sent yet, the server not
/// taking them), the next try.
const AGAIN: Duration = Duration::from_secs(5);
/// When the server refused it (public notes off, say), the next try.
const REFUSED: Duration = Duration::from_secs(600);

/// One of the links this person made.
struct Mine {
    info: PublicLinkInfo,
    keys: LinkKeys,
    /// What its stored copy shows.
    known: Option<PublicNote>,
}

/// The links this person made, by vault, and which of their notes to check.
#[derive(Default)]
pub struct Keeper {
    links: std::sync::Mutex<BTreeMap<String, Vec<Mine>>>,
    /// (vault, note) → (when, first change waiting).
    due: std::sync::Mutex<BTreeMap<(String, String), (Instant, Instant)>>,
    /// Links never used again (turned off, or seen to end), as the synced
    /// settings last said and since: checked again before each copy goes.
    off: std::sync::Mutex<BTreeSet<String>>,
}

impl Keeper {
    /// Load which of a vault's notes this person made public, open their
    /// keys and what their copies show, and check them soon. Links of
    /// theirs that ended are never used again (their synced settings keep
    /// their ids).
    pub async fn refresh(&self, session: &Session, vault_id: &str) -> Result<()> {
        if session.kind != notekpr_core::protocol::PrincipalKind::Human {
            return Ok(());
        }
        let list: PublicLinksResponse = session
            .api
            .get(&format!("/vaults/{vault_id}/public"))
            .await?;
        let ended: Vec<String> = {
            let had = self.links.lock().unwrap();
            had.get(vault_id)
                .into_iter()
                .flatten()
                .filter(|m| !list.links.iter().any(|l| l.id == m.info.id))
                .map(|m| m.info.id.clone())
                .collect()
        };
        for id in &ended {
            self.off.lock().unwrap().insert(id.clone());
            crate::prefs::forget_public_link(session, id).await?;
        }
        // The synced settings only when there is a link of ours to check —
        // and none used unless they can be read (they say which ended).
        if list.links.iter().any(|l| l.created_by == session.user_id) {
            let saved = crate::prefs::public_links_off(session)
                .await
                .context("reading which public links you turned off")?;
            self.off.lock().unwrap().extend(saved);
        }
        let off = self.off.lock().unwrap().clone();
        let mut mine = Vec::new();
        for l in list.links {
            if l.created_by != session.user_id || off.contains(&l.id) || ended.contains(&l.id) {
                continue;
            }
            let Some(env) = &l.key_envelope else { continue };
            let Ok(keys) = LinkKeys::open(
                session.account(),
                &session.user_id,
                vault_id,
                &l.object_id,
                &l.id,
                env,
            ) else {
                // Not sealed by this account for that note: never used.
                continue;
            };
            // (None yet: nothing to ask for.)
            let stored = match l.updated_at {
                Some(_) => session
                    .api
                    .get::<PublicCopyResponse>(&format!("/public/{}", l.id))
                    .await
                    .ok(),
                None => None,
            };
            let known = match stored {
                Some(r) => keys
                    .reader()
                    .open_copy(&r.verify_key, &r.copy, &r.signature)
                    .ok(),
                None => None,
            };
            mine.push(Mine {
                info: l,
                keys,
                known,
            });
        }
        let notes: Vec<String> = mine.iter().map(|m| m.info.object_id.clone()).collect();
        self.links
            .lock()
            .unwrap()
            .insert(vault_id.to_string(), mine);
        let now = Instant::now();
        let mut due = self.due.lock().unwrap();
        for n in notes {
            due.insert((vault_id.to_string(), n), (now + AGAIN, now));
        }
        Ok(())
    }

    /// Notes of a vault changed (`objects`), or its index did (names,
    /// icons, the trash): those of ours that are public are checked soon.
    pub fn changed(&self, vault_id: &str, objects: &[String], index: bool) {
        let ours: Vec<String> = {
            let links = self.links.lock().unwrap();
            links
                .get(vault_id)
                .into_iter()
                .flatten()
                .filter(|m| index || objects.contains(&m.info.object_id))
                .map(|m| m.info.object_id.clone())
                .collect()
        };
        for n in ours {
            self.schedule(vault_id, &n, PAUSE);
        }
    }

    fn schedule(&self, vault_id: &str, note: &str, after: Duration) {
        let now = Instant::now();
        let mut due = self.due.lock().unwrap();
        let e = due
            .entry((vault_id.to_string(), note.to_string()))
            .or_insert((now + after, now));
        e.0 = (now + after).min(e.1 + AT_MOST);
    }

    /// Put up the copies that are due (the sync daemon, each second).
    pub async fn put_up_due(&self, hub: &Hub) {
        let now = Instant::now();
        let due: Vec<(String, String)> = {
            let mut due = self.due.lock().unwrap();
            let ready: Vec<_> = due
                .iter()
                .filter(|(_, (at, _))| *at <= now)
                .map(|(k, _)| k.clone())
                .collect();
            for k in &ready {
                due.remove(k);
            }
            ready
        };
        for (vault_id, note) in due {
            if let Err(e) = self.put_up(hub, &vault_id, &note).await {
                tracing::warn!("putting up a public note's copy: {e:#}");
                self.schedule(&vault_id, &note, AGAIN * 6);
            }
        }
    }

    /// Check every public note of ours in `vault_id` now (a one-shot
    /// command, before it ends).
    pub async fn settle(&self, hub: &Hub, vault_id: &str) -> Result<()> {
        self.refresh(&hub.session, vault_id).await?;
        let notes: Vec<String> = {
            let mut due = self.due.lock().unwrap();
            let notes: Vec<String> = due
                .keys()
                .filter(|(v, _)| v == vault_id)
                .map(|(_, n)| n.clone())
                .collect();
            due.retain(|(v, _), _| v != vault_id);
            notes
        };
        for n in notes {
            self.put_up(hub, vault_id, &n).await?;
        }
        Ok(())
    }

    /// Put up a new copy of `note` if the stored one no longer shows it.
    async fn put_up(&self, hub: &Hub, vault_id: &str, note: &str) -> Result<()> {
        let session = &hub.session;
        let Some((id, keys, known, on_server)) = ({
            let links = self.links.lock().unwrap();
            links
                .get(vault_id)
                .into_iter()
                .flatten()
                .find(|m| m.info.object_id == note)
                .map(|m| {
                    (
                        m.info.id.clone(),
                        m.keys.clone(),
                        m.known.clone(),
                        m.info.files.clone().unwrap_or_default(),
                    )
                })
        }) else {
            return Ok(());
        };
        let Some(v) = hub.get(vault_id) else {
            return Ok(());
        };
        if hub.server_read_only().is_some() || hub.held().is_some() {
            self.schedule(vault_id, note, AGAIN * 6);
            return Ok(());
        }
        let (plan, covers_seq) = {
            let g = v.lock().await;
            // Our changes to it sent first.
            if g.replica.pending.iter().any(|p| p.object_id == note) || g.full {
                drop(g);
                self.schedule(vault_id, note, AGAIN);
                return Ok(());
            }
            match links::plan(&g.replica, note) {
                Some(p) => (p, g.replica.seq),
                None => return Ok(()),
            }
        };
        let mut file_of: BTreeMap<String, String> = known
            .as_ref()
            .map(|k| k.files_by_attachment())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, f)| on_server.contains(f))
            .collect();
        for f in plan.files() {
            if file_of.contains_key(&f.attachment) {
                continue;
            }
            let bytes = session.attachment(&v, &f.attachment).await?;
            let (fid, ct) = keys.seal_file(&bytes);
            session
                .api
                .put_bytes(&format!("/public/{id}/files/{fid}"), &ct)
                .await?;
            file_of.insert(f.attachment.clone(), fid);
        }
        let Some(copy) = plan.finish(&file_of, notekpr_core::now_ms()) else {
            return Ok(());
        };
        if known.as_ref().is_some_and(|k| k.same_as(&copy)) {
            return Ok(());
        }
        let files: Vec<String> = copy.files.keys().cloned().collect();
        // Turned off meanwhile: never again.
        if self.off.lock().unwrap().contains(&id) {
            return Ok(());
        }
        let sealed = keys.seal_copy(&copy);
        let req = PublicCopyUpdate {
            copy: sealed.copy,
            signature: sealed.signature,
            files: files.clone(),
            covers_seq,
        };
        match session
            .api
            .put::<_, serde_json::Value>(&format!("/public/{id}/copy"), &req)
            .await
        {
            Ok(_) => {
                let mut links = self.links.lock().unwrap();
                if let Some(m) = links
                    .get_mut(vault_id)
                    .into_iter()
                    .flatten()
                    .find(|m| m.info.id == id)
                {
                    m.known = Some(copy);
                    m.info.files = Some(files);
                }
                Ok(())
            }
            // A copy covering more is stored, files went, or the link
            // ended: what the server has now.
            Err(e) if matches!(e.status(), Some(404 | 409)) => {
                self.refresh(session, vault_id).await
            }
            // Refused (public notes off, no longer an owner): much later.
            Err(e) if e.status() == Some(403) => {
                self.schedule(vault_id, note, REFUSED);
                Ok(())
            }
            Err(e) => Err(anyhow!(e)),
        }
    }

    /// The whole link of a public note, if this person made it.
    pub fn address(&self, session: &Session, vault_id: &str, note: &str) -> Option<String> {
        let links = self.links.lock().unwrap();
        links
            .get(vault_id)?
            .iter()
            .find(|m| m.info.object_id == note)
            .map(|m| m.keys.address(&session.profile.server))
    }

    fn add(&self, vault_id: &str, mine: Mine) {
        let mut links = self.links.lock().unwrap();
        let list = links.entry(vault_id.to_string()).or_default();
        list.retain(|m| m.info.object_id != mine.info.object_id);
        list.push(mine);
    }
}

/// The note at `path` of a vault: its vault's and its own id.
async fn note_at(v: &SharedVault, path: &str) -> Result<(String, String)> {
    let g = v.lock().await;
    let (_, e) = g.find_note(path)?;
    Ok((g.id().to_string(), e.id))
}

/// `notekpr publish`: make a note public (or say its link, if it is).
/// Returns its link.
pub async fn publish(hub: &Hub, v: &SharedVault, path: &str) -> Result<String> {
    let session = &hub.session;
    let (vault_id, note) = note_at(v, path).await?;
    crate::manage::require_owner(&*v.lock().await)?;
    hub.public.refresh(session, &vault_id).await?;
    if let Some(a) = hub.public.address(session, &vault_id, &note) {
        return Ok(a);
    }
    let list: PublicLinksResponse = session
        .api
        .get(&format!("/vaults/{vault_id}/public"))
        .await?;
    if list.links.iter().any(|l| l.object_id == note) {
        bail!("'{path}' is public already: another owner made its link (only their apps have it)");
    }
    let keys = LinkKeys::generate();
    let req = CreatePublicLink {
        id: keys.id(),
        verify_key: keys.verify_key().to_vec(),
        key_envelope: keys.seal(session.account(), &session.user_id, &vault_id, &note),
    };
    let info: PublicLinkInfo = session
        .api
        .post(&format!("/vaults/{vault_id}/objects/{note}/public"), &req)
        .await
        .with_context(|| format!("making '{path}' public"))?;
    let address = keys.address(&session.profile.server);
    hub.public.add(
        &vault_id,
        Mine {
            info,
            keys,
            known: None,
        },
    );
    hub.public.put_up(hub, &vault_id, &note).await?;
    Ok(address)
}

/// `notekpr unpublish`: turn a note's public link off (any owner).
pub async fn unpublish(hub: &Hub, v: &SharedVault, path: &str) -> Result<()> {
    let session = &hub.session;
    let (vault_id, note) = note_at(v, path).await?;
    crate::manage::require_owner(&*v.lock().await)?;
    let list: PublicLinksResponse = session
        .api
        .get(&format!("/vaults/{vault_id}/public"))
        .await?;
    let Some(l) = list.links.iter().find(|l| l.object_id == note) else {
        bail!("'{path}' isn't public");
    };
    hub.public.off.lock().unwrap().insert(l.id.clone());
    session
        .api
        .delete(&format!("/vaults/{vault_id}/objects/{note}/public"))
        .await?;
    crate::prefs::forget_public_link(session, &l.id).await?;
    hub.public.refresh(session, &vault_id).await
}

/// A vault's public notes: path, who made the link, when its copy last
/// changed, and the link if this person made it.
pub struct Listed {
    pub path: String,
    pub made_by: String,
    pub updated_at: Option<i64>,
    pub address: Option<String>,
}

/// `notekpr public-notes`.
pub async fn list(hub: &Hub, v: &SharedVault) -> Result<Vec<Listed>> {
    let session = &hub.session;
    let vault_id = v.lock().await.id().to_string();
    hub.public.refresh(session, &vault_id).await?;
    let list: PublicLinksResponse = session
        .api
        .get(&format!("/vaults/{vault_id}/public"))
        .await?;
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut out = Vec::new();
    let paths: BTreeMap<String, String> = {
        let g = v.lock().await;
        g.replica
            .index
            .resolved_paths()
            .into_iter()
            .map(|(p, e)| (e.id, p))
            .collect()
    };
    let wanted: BTreeSet<String> = list.links.iter().map(|l| l.created_by.clone()).collect();
    for u in wanted {
        let name = if u == session.user_id {
            "you".to_string()
        } else {
            session
                .api
                .user(&u)
                .await
                .map(|p| p.display_name)
                .unwrap_or(u.clone())
        };
        names.insert(u, name);
    }
    for l in list.links {
        out.push(Listed {
            path: paths
                .get(&l.object_id)
                .cloned()
                .unwrap_or_else(|| format!("(in the trash: {})", l.object_id)),
            made_by: names.get(&l.created_by).cloned().unwrap_or_default(),
            updated_at: l.updated_at,
            address: hub.public.address(session, &vault_id, &l.object_id),
        });
    }
    Ok(out)
}
