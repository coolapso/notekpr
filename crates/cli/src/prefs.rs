//! The person's synced, encrypted preferences, which the web app keeps:
//! read and changed field by field, so every field the web app keeps stays
//! as it is. Agents have none.
//!
//! Whom the person's apps trust (`pins`, `share_roots`, `log_heads`) and
//! the counter are also kept in the profile, as last seen: the server can
//! hand us an older copy, but what we save again never lacks them nor
//! counts lower (else the web app would take it as the newest and forget).

use anyhow::{Context, Result, bail};
use notekpr_core::protocol::{PrefsBlob, PrincipalKind, PutPrefsRequest};
use notekpr_sync::members::{self, LogHeads};
use serde_json::{Map, Value};

use crate::profile::SyncedTrust;
use crate::session::Session;

/// The preferences' fields as saved (empty if none were saved yet), with
/// whom the person's apps trust as far as we have seen kept in them.
pub async fn read(session: &Session) -> Result<(Map<String, Value>, PrefsBlob)> {
    let blob: PrefsBlob = session
        .api
        .get("/me/prefs")
        .await
        .context("reading your settings")?;
    let mut fields = match &blob.ciphertext {
        Some(ct) => {
            let pt = session.account().open_private(&session.user_id, ct)?;
            serde_json::from_slice(&pt).context("your settings can't be read")?
        }
        None => Map::new(),
    };
    let seen = session.profiles.update(|p| p.synced_trust.clone())?;
    let trust = keep_trust(&mut fields, &seen);
    if trust != seen {
        session.profiles.update(|p| p.synced_trust = trust)?;
    }
    Ok((fields, blob))
}

fn trust_of(prefs: &Map<String, Value>) -> SyncedTrust {
    SyncedTrust {
        counter: prefs.get("counter").and_then(Value::as_u64).unwrap_or(0),
        pins: field(prefs, "pins"),
        share_roots: field(prefs, "share_roots"),
        log_heads: field(prefs, "log_heads"),
        public_links_off: field(prefs, "public_links_off"),
        pq_pins: field(prefs, "pq_pins"),
        kem_seen: field(prefs, "kem_seen"),
        hybrid_seen: field(prefs, "hybrid_seen"),
        hybrid_seen_at: field(prefs, "hybrid_seen_at"),
    }
}

fn field<T: serde::de::DeserializeOwned + Default>(prefs: &Map<String, Value>, name: &str) -> T {
    prefs
        .get(name)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// Keep in `prefs` what `seen` has (`notekpr_sync::members::keep_known`),
/// and its counter at least as far: what the two hold together.
fn keep_trust(prefs: &mut Map<String, Value>, seen: &SyncedTrust) -> SyncedTrust {
    let mut t = trust_of(prefs);
    members::keep_known(&mut t.pins, &seen.pins);
    members::keep_known(&mut t.share_roots, &seen.share_roots);
    members::keep_heads(&mut t.log_heads, &seen.log_heads);
    members::keep_known(&mut t.pq_pins, &seen.pq_pins);
    t.kem_seen |= seen.kem_seen;
    t.hybrid_seen |= seen.hybrid_seen;
    t.hybrid_seen_at = earliest(t.hybrid_seen_at, seen.hybrid_seen_at);
    for id in &seen.public_links_off {
        if !t.public_links_off.contains(id) {
            t.public_links_off.push(id.clone());
        }
    }
    t.counter = t.counter.max(seen.counter);
    let set = |prefs: &mut Map<String, Value>, name: &str, v: Value| {
        prefs.insert(name.to_string(), v);
    };
    set(prefs, "counter", t.counter.into());
    for (name, v) in [
        ("pins", serde_json::to_value(&t.pins)),
        ("share_roots", serde_json::to_value(&t.share_roots)),
        ("log_heads", serde_json::to_value(&t.log_heads)),
        (
            "public_links_off",
            serde_json::to_value(&t.public_links_off),
        ),
        ("pq_pins", serde_json::to_value(&t.pq_pins)),
        ("kem_seen", serde_json::to_value(t.kem_seen)),
        ("hybrid_seen", serde_json::to_value(t.hybrid_seen)),
        ("hybrid_seen_at", serde_json::to_value(t.hybrid_seen_at)),
    ] {
        if let Ok(v) = v {
            set(prefs, name, v);
        }
    }
    t
}

/// The earlier of two times, 0 being none.
pub fn earliest(a: i64, b: i64) -> i64 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (a, b) => a.min(b),
    }
}

/// Change the preferences with `change` (which says whether it changed
/// anything) and save them, again from a fresh copy if another device
/// saved meanwhile.
pub async fn update(
    session: &Session,
    change: impl Fn(&mut Map<String, Value>) -> bool,
) -> Result<()> {
    for _ in 0..3 {
        let (mut prefs, blob) = read(session).await?;
        if !change(&mut prefs) {
            return Ok(());
        }
        // Goes up with every save, inside the encryption (the web app keeps
        // the newest copy it has seen).
        let counter = prefs.get("counter").and_then(Value::as_u64).unwrap_or(0);
        prefs.insert("counter".into(), (counter + 1).into());
        let pt = serde_json::to_vec(&prefs)?;
        let req = PutPrefsRequest {
            ciphertext: session.account().seal_private(&session.user_id, &pt),
            expected_version: blob.version,
        };
        match session.api.put::<_, PrefsBlob>("/me/prefs", &req).await {
            Ok(_) => {
                let saved = trust_of(&prefs);
                session.profiles.update(|p| p.synced_trust = saved)?;
                return Ok(());
            }
            // Saved meanwhile on another device: read it again.
            Err(e) if e.status() == Some(409) => continue,
            Err(e) => return Err(anyhow::anyhow!(e).context("saving your settings")),
        }
    }
    bail!("your settings keep changing on another device; try again")
}

fn heads_of(prefs: &Map<String, Value>) -> LogHeads {
    field(prefs, "log_heads")
}

/// Where the person's apps last saw each vault's membership log
/// (`notekpr_sync::members::LogHead`). Empty for agents.
pub async fn log_heads(session: &Session) -> Result<LogHeads> {
    if session.kind == PrincipalKind::Agent {
        return Ok(LogHeads::new());
    }
    Ok(heads_of(&read(session).await?.0))
}

/// Save where a verified log stands, unless a further head is saved.
pub async fn save_log_head(session: &Session, vault_id: &str, head: (u64, Vec<u8>)) -> Result<()> {
    if session.kind == PrincipalKind::Agent {
        return Ok(());
    }
    update(session, |prefs| {
        let mut heads = heads_of(prefs);
        if !members::note_head(&mut heads, vault_id, Some(head.clone())) {
            return false;
        }
        match serde_json::to_value(&heads) {
            Ok(v) => {
                prefs.insert("log_heads".into(), v);
                true
            }
            Err(_) => false,
        }
    })
    .await
}

/// Public links (docs/protocol.md §5.7) this person turned off, or saw end:
/// their apps never put up a copy under them again. Empty for agents.
pub async fn public_links_off(session: &Session) -> Result<Vec<String>> {
    if session.kind == PrincipalKind::Agent {
        return Ok(Vec::new());
    }
    Ok(field(&read(session).await?.0, "public_links_off"))
}

/// Never use the public link `id` again, on any of this person's devices.
pub async fn forget_public_link(session: &Session, id: &str) -> Result<()> {
    if session.kind == PrincipalKind::Agent {
        return Ok(());
    }
    update(session, |prefs| {
        let mut off: Vec<String> = field(prefs, "public_links_off");
        if off.iter().any(|x| x == id) {
            return false;
        }
        off.push(id.to_string());
        prefs.insert("public_links_off".into(), off.into());
        true
    })
    .await
}
