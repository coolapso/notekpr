//! The vault membership log in the browser (R3; rules in
//! `notekpr_sync::members`): verified whenever a vault's keys load,
//! with the vault keys checked against the owners' commitments. Owners sign
//! every membership change and give vault keys only to members the log
//! vouches for.

use notekpr_core::keys::{AccountPublic, VaultKeyring};
use notekpr_core::memberlog::{self, KeyCheckError, LogBody, LogEntry, LogError};
use notekpr_sync::members::{self as rules, MemberLog};

use super::*;

/// The key a vault's log is checked against: its creator's, who signed its
/// first entry — ours if we made it, else the key that entry pins for them,
/// checked against our pin for that person (trust on first use). `Ok(None)`:
/// no log yet; `Err`: a security problem.
fn creator_key(entries: &[LogEntry]) -> Result<Option<AccountPublic>, String> {
    if entries.is_empty() {
        return Ok(None);
    }
    let (creator, key) = memberlog::creator(entries).ok_or(
        "Security warning: this vault's membership history doesn't start as it should. The server may have been tampered with; tell the vault's owners and your administrator.",
    )?;
    step(|c| {
        if creator == c.user_id {
            return Ok(c.account.as_ref().map(|a| a.public()));
        }
        match engine::check_pin(&mut c.prefs.pins, &creator, &key.fingerprint()) {
            engine::PinStatus::Changed => Err(
                "Security warning: the encryption key of the person who created this vault changed since you last saw it. Membership changes can't be trusted until you compare fingerprints with them.".to_string(),
            ),
            engine::PinStatus::New => {
                save_prefs(c);
                Ok(Some(key))
            }
            engine::PinStatus::Match => Ok(Some(key)),
        }
    })
}

/// Remember where a verified log stands: in this browser, and for our
/// other apps in the synced preferences.
pub(crate) fn note_head(uid: &str, vault_id: &str, head: Option<(u64, Vec<u8>)>) {
    storage::set_log_seen(uid, vault_id, head.clone());
    step(|c| {
        if rules::note_head(&mut c.prefs.log_heads, vault_id, head) {
            save_prefs(c);
        }
    });
}

/// What a vault's keys were checked against ([`check_keys`]).
pub(super) struct Checked {
    pub log: MemberLog,
    /// The log as the server has it now, verified just now. Otherwise an
    /// earlier verified copy (the server couldn't give it): good for
    /// checking keys and authors, never for acting on as an owner.
    pub fresh: bool,
}

/// Why a vault's keys can't be used ([`check_keys`]).
pub(super) enum Unchecked {
    /// The server can't give the log now, and no earlier copy covers the
    /// keys: try again later.
    Unavailable(String),
    /// A security problem, to show instead of the vault.
    Refused(String),
}

const LOG_UNAVAILABLE: &str = "Who is in this vault can't be checked right now, so it isn't opened yet. It opens once the server answers again.";

/// Check `ring` against the vault's membership log before anything uses
/// it: the log as the server has it, verified now, or, when the server
/// can't give it, the copy verified earlier (this session's, else the one
/// kept for offline use). Keys no verified log vouches for are never used.
pub(super) async fn check_keys(vault_id: &str, ring: &VaultKeyring) -> Result<Checked, Unchecked> {
    match load_log(vault_id, ring).await {
        Ok(Some(log)) => return Ok(Checked { log, fresh: true }),
        Err(e) => return Err(Unchecked::Refused(e)),
        Ok(None) => {}
    }
    let earlier = match step(|c| c.member_logs.get(vault_id).cloned()) {
        Some(log) => Some(log),
        None => match step(|c| offline::stored_log(c, vault_id)) {
            Some(entries) => Some(verify_stored(vault_id, entries)?),
            None => None,
        },
    };
    let Some(log) = earlier else {
        return Err(Unchecked::Unavailable(LOG_UNAVAILABLE.into()));
    };
    match log.check_keyring(ring) {
        Ok(()) => Ok(Checked { log, fresh: false }),
        // Keys newer than our copy of the log: wait for the server's.
        Err(KeyCheckError::Unannounced(_)) => Err(Unchecked::Unavailable(LOG_UNAVAILABLE.into())),
        Err(e) => Err(Unchecked::Refused(keys_refused(&e))),
    }
}

/// A log kept for offline use, verified again (it was when kept; only the
/// server's copies are checked for rollback).
fn verify_stored(vault_id: &str, entries: Vec<LogEntry>) -> Result<MemberLog, Unchecked> {
    let anchor = match creator_key(&entries).map_err(Unchecked::Refused)? {
        Some(k) => k,
        None => step(|c| c.account.as_ref().map(|a| a.public()))
            .ok_or_else(|| Unchecked::Refused("no account keys on this device".into()))?,
    };
    let log = MemberLog::verify(vault_id, &anchor, entries, None)
        .map_err(|e| Unchecked::Refused(log_refused(e)))?;
    check_log_pq(&log).map_err(Unchecked::Refused)?;
    Ok(log)
}

/// The post-quantum keys a verified log gives people (#79), every pair it
/// ever gave, against ours and our pins: other keys are refused like a
/// changed key; whoever had no pin yet is pinned.
fn check_log_pq(log: &MemberLog) -> Result<(), String> {
    let Some(state) = &log.state else {
        return Ok(());
    };
    step(|c| super::pq::check_bindings(c, state.pq_bindings())).map_err(|who| format!(
        "Security warning: this vault's membership history gives someone ({who}) other post-quantum keys than the ones your apps know. The server may have been tampered with; tell the vault's owners and your administrator."
    ))
}

fn log_refused(e: LogError) -> String {
    match e {
        LogError::Newer(_) => format!(
            "Who is in this vault was changed by a newer version of notekpr: {} to open it.",
            crate::desktop::get_newer()
        ),
        e => format!(
            "Security warning: this vault's membership history doesn't check out ({e}). The server may have been tampered with; tell the vault's owners and your administrator."
        ),
    }
}

fn keys_refused(e: &KeyCheckError) -> String {
    format!(
        "Security warning: {e}. The server may be trying to read new notes, so this vault isn't opened. Tell the vault's owners and your administrator."
    )
}

/// Fetch and verify a vault's membership log and check `ring` against it.
/// `Ok(None)`: the server can't be reached (nothing is checked or changed:
/// [`check_keys`] decides what that means for keys). `Err`: a security
/// problem, to show instead of the vault.
pub(super) async fn load_log(
    vault_id: &str,
    ring: &VaultKeyring,
) -> Result<Option<MemberLog>, String> {
    let uid = step(|c| c.user_id.clone());
    let mut attempt = 0;
    loop {
        attempt += 1;
        let entries = match api::get::<MemberLogResponse>(&format!("/vaults/{vault_id}/log")).await
        {
            Ok(r) => r.entries,
            Err(e) if e.status == 0 || e.status >= 500 => return Ok(None),
            Err(e) => return Err(e.message),
        };
        // Signed out meanwhile: nothing to remember for that account.
        if step(|c| c.user_id != uid) {
            return Ok(None);
        }
        // Without entries there's nothing the key checks.
        let anchor = match creator_key(&entries)? {
            Some(k) => k,
            None => step(|c| c.account.as_ref().map(|a| a.public()))
                .ok_or("no account keys on this device")?,
        };
        let seen = storage::log_seen(&uid, vault_id);
        let log = MemberLog::verify(
            vault_id,
            &anchor,
            entries,
            seen.as_ref().map(|(s, h)| (*s, h.as_slice())),
        )
        .map_err(log_refused)?;
        // Where our other apps saw it last, for a browser that never did.
        if let Some(head) = step(|c| c.prefs.log_heads.get(vault_id).cloned()) {
            log.check_head(&head).map_err(log_refused)?;
        }
        check_log_pq(&log)?;
        match log.check_keyring(ring) {
            Ok(()) => {
                note_head(&uid, vault_id, log.head());
                return Ok(Some(log));
            }
            // A rotation between reading the keys and the log.
            Err(KeyCheckError::Unannounced(_)) if attempt == 1 => continue,
            Err(e) => return Err(keys_refused(&e)),
        }
    }
}

/// Reload the vault's log after a change (keeps the old one if offline).
/// `true`: a log verified just now is in place, as owner actions need
/// (giving keys, rotating them); `false`: it couldn't be had.
pub async fn reload_log(vault_id: &str) -> bool {
    let Some(ring) = step(|c| Some(c.replicas.get(vault_id)?.keyring.clone())) else {
        return false;
    };
    match load_log(vault_id, &ring).await {
        Ok(Some(log)) => {
            let applied = step(|c| {
                offline::note(c, |b| {
                    b.logs.insert(vault_id.to_string(), log.entries.clone());
                });
                c.member_logs.insert(vault_id.to_string(), log);
                super::vaults::publish_vaults(c);
                apply_authors(c, vault_id)
            });
            after_apply(vault_id, applied);
            true
        }
        Ok(None) => false,
        Err(e) => {
            error(e);
            false
        }
    }
}

/// Owner actions (giving or renewing keys) act on the log as the server
/// has it now: reload it, or say why not.
pub async fn fresh_log(vault_id: &str) -> Result<(), String> {
    if reload_log(vault_id).await {
        Ok(())
    } else {
        Err("Who is in this vault can't be checked right now; please try again in a moment.".into())
    }
}

/// Check the vault's content against who may write it, from its log, and
/// what waited for a fresh log once more. Returns what that let through
/// (for `after_apply`).
pub(super) fn apply_authors(c: &mut Core, vault_id: &str) -> engine::Applied {
    let authors = c.member_logs.get(vault_id).and_then(|l| l.authors());
    let Some(r) = c.replicas.get_mut(vault_id).filter(|r| r.member) else {
        return engine::Applied::default();
    };
    let rechecked = r.needs_log();
    let (applied, errors) = r.set_authors(authors);
    let refused = errors
        .iter()
        .filter(|e| matches!(e, engine::EngineError::Author(_)))
        .count();
    let needs_keys = rechecked && r.needs_keys();
    if refused > 0 {
        util::warn(&format!(
            "refused {refused} change(s) not signed by someone who may write here"
        ));
    }
    // What passed may still need a key we don't have yet.
    if needs_keys {
        keys_missing(c, vault_id);
    }
    applied
}

/// Content by someone our copy of the log doesn't know yet waits for a
/// fresh copy: reload it, then that content is checked again.
pub(super) fn log_missing(c: &Core, vault_id: &str) {
    if c.replicas.get(vault_id).is_some_and(|r| r.needs_log()) {
        let v = vault_id.to_string();
        leptos::task::spawn_local(async move {
            reload_log(&v).await;
        });
    }
}

/// Owner: sign `body` into the vault's log.
async fn append(vault_id: &str, body: LogBody) -> Result<(), String> {
    let entry = step(|c| log_entry(c, vault_id, body)).ok_or("the vault has no membership log")?;
    api::post::<_, ()>(
        &format!("/vaults/{vault_id}/log"),
        &AppendLogRequest { entry },
    )
    .await
    .map_err(|e| e.message)?;
    reload_log(vault_id).await;
    Ok(())
}

/// Owner: sign the keys of shared notes given before grants were signed, or
/// by someone no longer an owner, so the people they are shared with can
/// use them.
pub(super) async fn sign_missing_grants(vault_id: String) {
    if let Err(e) = sign_missing_grants_now(&vault_id).await {
        util::warn(&format!("note keys not all signed: {e}"));
    }
}

/// [`sign_missing_grants`], saying whether every grant was: an owner's
/// post-quantum keys go into the log only once (#79).
async fn sign_missing_grants_now(vault_id: &str) -> Result<(), String> {
    // Never with Ed25519 alone to a server that stopped taking both halves.
    let hybrid = step(super::pq::takes_hybrid)?;
    let shared = step(|c| {
        c.replicas
            .get(vault_id)
            .map(|r| r.shared.clone())
            .unwrap_or_default()
    });
    for note in shared {
        let shares = match api::get::<Vec<ObjectShareInfo>>(&format!(
            "/vaults/{vault_id}/objects/{note}/shares"
        ))
        .await
        {
            Ok(s) => s,
            Err(e) if e.status == 404 => continue,
            Err(e) => return Err(e.message),
        };
        let grants = step(|c| {
            let ring = c.replicas.get(vault_id)?.doc_keys.get(&note)?;
            Some(rules::missing_grant_signatures(
                c.account.as_ref()?,
                c.member_logs.get(vault_id)?,
                vault_id,
                &note,
                ring,
                &shares,
                hybrid,
            ))
        })
        .ok_or("a shared note's key isn't loaded")?;
        for grants in grants.chunks(rules::GRANTS_PER_REQUEST) {
            api::put::<_, ()>(
                &format!("/vaults/{vault_id}/objects/{note}/keys/signatures"),
                &SignGrantsRequest {
                    grants: grants.to_vec(),
                },
            )
            .await
            .map_err(|e| e.message)?;
        }
    }
    Ok(())
}

/// Owner: make sure the vault's log has started and requires every change
/// to be signed by its author (signing in the people single notes are
/// already shared with first, so their edits keep counting). A vault
/// `made_now` requires it from its start: the server stores that with it
/// (`signed_from_start`), and if it didn't (an older server, or one leaving
/// it out), never from a later point the server names, which would exempt
/// whatever it places before.
pub async fn sign_vault(vault_id: String, made_now: bool) {
    // One at a time per vault (`Core::signing_logs`): a vault being made
    // here, or signed already, is left to that.
    if !step(|c| c.signing_logs.insert(vault_id.clone())) {
        return;
    }
    sign_claimed(&vault_id, made_now).await;
    step(|c| c.signing_logs.remove(&vault_id));
}

/// [`sign_vault`] for a vault this app has just made, which it claimed when
/// it added the vault (`Core::signing_logs`): from its start.
pub async fn sign_made_vault(vault_id: String) {
    sign_claimed(&vault_id, true).await;
    step(|c| c.signing_logs.remove(&vault_id));
}

async fn sign_claimed(vault_id: &str, made_now: bool) {
    if !step(|c| member_log(c, vault_id).has_log()) {
        start_log(vault_id.to_string()).await;
    }
    // Our own keys first (#79): then what we sign needs both halves.
    if let Err(e) = write_pq_keys(vault_id).await {
        util::warn(&format!("could not write down post-quantum keys: {e}"));
    }
    if step(|c| member_log(c, vault_id).needs_signatures())
        && let Err(e) = require_signatures(vault_id, made_now).await
    {
        util::warn(&format!("could not require signed changes: {e}"));
    }
    // And those of whom that signed in.
    if let Err(e) = write_pq_keys(vault_id).await {
        util::warn(&format!("could not write down post-quantum keys: {e}"));
    }
}

/// [`write_pq_keys`] now, whenever it last tried (before making someone an
/// owner, who must have keys in the log once we do).
pub async fn write_pq_keys_now(vault_id: &str) -> Result<(), String> {
    step(|c| c.pq_written.remove(vault_id));
    write_pq_keys(vault_id).await
}

/// Owner: write into the vault's log the post-quantum keys of whoever it
/// lists without (#79): ours first, then other owners', members' and those
/// of people notes are shared with, as the server shows them, checked
/// against the account keys the log has and our pins. Once a try at a
/// log's head, or an hour later (someone may have keys now); one of this
/// browser's tabs at a time, on the log as the server has it then.
async fn write_pq_keys(vault_id: &str) -> Result<(), String> {
    let go = step(|c| -> Result<bool, String> {
        let log = member_log(c, vault_id);
        if !log.lacks_pq() || !super::pq::takes_hybrid(c)? {
            return Ok(false);
        }
        let head = log.head().map(|(_, h)| h).unwrap_or_default();
        let now = js_sys::Date::now();
        if c.pq_written
            .get(vault_id)
            .is_some_and(|(h, at)| *h == head && now - at < 3_600_000.0)
        {
            return Ok(false);
        }
        c.pq_written.insert(vault_id.to_string(), (head, now));
        Ok(true)
    })?;
    if !go {
        return Ok(());
    }
    let uid = step(|c| c.user_id.clone());
    let lock = format!("notekpr.pq-log.{uid}.{vault_id}");
    let v = vault_id.to_string();
    util::with_lock(&lock, async move { write_pq_keys_held(&v).await })
        .await
        .unwrap_or(Err(
            "this browser can't coordinate its tabs (no Web Locks)".into()
        ))
}

/// [`write_pq_keys`], holding its lock.
async fn write_pq_keys_held(vault_id: &str) -> Result<(), String> {
    // Another tab may have written them meanwhile; and our own keys must be
    // on the server before an entry gives them.
    fresh_log(vault_id).await?;
    let Some(state) =
        step(|c| member_log(c, vault_id).state).filter(|s| !s.lacking_pq().is_empty())
    else {
        return Ok(());
    };
    let uid = step(|c| c.user_id.clone());
    let lacking = state.lacking_pq();
    if lacking.iter().any(|m| m.user_id == uid) {
        super::pq::publish().await?;
    }
    let others: Vec<&memberlog::LogMember> = lacking.iter().filter(|m| m.user_id != uid).collect();
    let mut shown = std::collections::BTreeMap::new();
    if others.iter().any(|m| state.member(&m.user_id).is_some()) {
        let all: Vec<AccountPqKeys> = api::get(&format!("/vaults/{vault_id}/pq-keys"))
            .await
            .map_err(|e| e.message)?;
        shown.extend(all.into_iter().map(|k| (k.user_id.clone(), k)));
    }
    for m in others.iter().filter(|m| state.member(&m.user_id).is_none()) {
        if let Some(k) = super::pq::shown_keys(&m.user_id).await? {
            shown.insert(m.user_id.clone(), k);
        }
    }
    let bodies = step(|c| {
        let a = c.account.as_ref()?;
        let mut pins = c.prefs.pq_pins.clone();
        let (bodies, refused) =
            notekpr_sync::pq::pq_keys_entries(&state, &c.user_id, a, &shown, &mut pins);
        // Nothing is sealed to keys that don't check out either, and
        // someone who reset their account shows keys the log's account key
        // doesn't vouch for until an owner pins their new one: not alarmed.
        for (who, why) in &refused {
            util::warn(&format!(
                "not writing down the post-quantum keys of {who}: {why:?}"
            ));
        }
        if pins != c.prefs.pq_pins {
            for (k, v) in pins {
                c.prefs.pq_pins.entry(k).or_insert(v);
            }
            save_prefs(c);
        }
        Some(bodies)
    })
    .unwrap_or_default();
    // An owner's keys only once every grant without its second half was
    // signed again (#79): once they're in the log, the people a note is
    // shared with need both halves of that owner's grants. The vault's keys
    // reloaded first, so the shared notes and their keys are current.
    let (owners, mut bodies) = notekpr_sync::pq::owners_keys_apart(&state, bodies);
    if !owners.is_empty() {
        // Our own invitations' second halves too, before our keys are in
        // the log (an owner's app then needs both to add anyone by them).
        if let Ok(list) = api::get::<InvitationsResponse>("/invitations").await
            && let Err(e) = super::invitations::add_pq_halves(&list).await
        {
            util::warn(&format!("invitations' second halves not added: {e}"));
        }
        super::reload_vault_keys(vault_id.to_string()).await;
        match sign_missing_grants_now(vault_id).await {
            Ok(()) => bodies = owners.into_iter().chain(bodies).collect(),
            Err(e) => util::warn(&format!(
                "owners' post-quantum keys not written down yet: note keys not all signed again ({e})"
            )),
        }
    }
    for body in bodies {
        append(vault_id, body).await?;
    }
    // Tried at the head that leaves us: whoever still lacks keys has none
    // to write down yet.
    step(|c| {
        let head = member_log(c, vault_id).head().map(|(_, h)| h);
        if let Some(h) = head {
            c.pq_written
                .insert(vault_id.to_string(), (h, js_sys::Date::now()));
        }
    });
    Ok(())
}

async fn require_signatures(vault_id: &str, made_now: bool) -> Result<(), String> {
    let shared = step(|c| {
        c.replicas
            .get(vault_id)
            .map(|r| r.shared.clone())
            .unwrap_or_default()
    });
    for note in shared {
        let shares: Vec<ObjectShareInfo> =
            match api::get(&format!("/vaults/{vault_id}/objects/{note}/shares")).await {
                Ok(s) => s,
                Err(e) if e.status == 404 => continue,
                Err(e) => return Err(e.message),
            };
        for sh in shares {
            let Some(Ok(key)) = sh.user.account_key.as_ref().map(|k| k.verify()) else {
                continue;
            };
            let (st, logged) = step(|c| {
                (
                    engine::check_pin(&mut c.prefs.pins, &sh.user.id, &key.fingerprint()),
                    member_log(c, vault_id).has_share(&note, &sh.user.id, &sh.role, &key),
                )
            });
            if st == engine::PinStatus::Changed {
                return Err(format!("the key of {} changed", sh.user.display_name));
            }
            if !logged {
                // With the post-quantum keys the log has for them, if
                // any; others are written down after (`write_pq_keys`).
                let member = step(|c| {
                    member_log(c, vault_id).listing(
                        &sh.user.id,
                        sh.role.clone(),
                        Some(&key),
                        &engine::KemKeys::none(),
                        false,
                    )
                });
                append(
                    vault_id,
                    LogBody::Share {
                        object_id: note.clone(),
                        member,
                    },
                )
                .await?;
            }
        }
    }
    step(|c| save_prefs(c));
    let from_seq = if made_now {
        0
    } else {
        api::get::<VaultInfo>(&format!("/vaults/{vault_id}"))
            .await
            .map_err(|e| e.message)?
            .head_seq
    };
    append(vault_id, LogBody::RequireSigned { from_seq }).await
}

/// Whether an entry for `log` may go to the server now (#79): a log with
/// post-quantum keys or signatures, only to one whose `/info` lists hybrid
/// signatures (`MemberLog::sendable`). Otherwise no entry is signed, and a
/// request without one is refused.
fn sendable(log: &MemberLog) -> bool {
    let listed = ui()
        .server
        .get_untracked()
        .is_some_and(|i| i.takes_hybrid());
    let ok = log.sendable(listed);
    if !ok {
        util::warn(
            "the server doesn't take post-quantum signatures, which this vault's history has: nothing is changed in it",
        );
    }
    ok
}

/// Sign `body` as the vault's next log entry (`None`: no log yet, or one
/// the server can't take, [`sendable`]).
pub fn log_entry(c: &Core, vault_id: &str, body: LogBody) -> Option<LogEntry> {
    let log = c.member_logs.get(vault_id).filter(|l| sendable(l))?;
    log.next(
        c.account.as_ref()?,
        &c.user_id,
        vault_id,
        body,
        util::now_ms(),
    )
}

/// Sign `body` as the entry after `prev` (signed, not sent yet: two changes
/// in one request), or as the next one.
pub fn log_entry_after(
    c: &Core,
    vault_id: &str,
    prev: Option<&LogEntry>,
    body: LogBody,
) -> Option<LogEntry> {
    let log = c.member_logs.get(vault_id).filter(|l| sendable(l))?;
    log.next_after(
        c.account.as_ref()?,
        &c.user_id,
        vault_id,
        prev,
        body,
        util::now_ms(),
    )
}

pub fn member_log(c: &Core, vault_id: &str) -> MemberLog {
    c.member_logs.get(vault_id).cloned().unwrap_or_default()
}

/// Whether the owner's log lists the member with this role and key. Without
/// a verified log, nobody is.
pub fn vouched(c: &Core, vault_id: &str, m: &MemberInfo) -> bool {
    c.member_logs
        .get(vault_id)
        .is_some_and(|l| l.vouches_for(m))
}

/// Whether the log has the note shared with the server's recipient `s`, in
/// that role and with that key: only they get its keys. Without a verified
/// log, nobody is.
pub fn vouched_share(c: &Core, vault_id: &str, note: &str, s: &ObjectShareInfo) -> bool {
    c.member_logs
        .get(vault_id)
        .is_some_and(|l| l.vouches_for_share(note, s))
}

/// Owner: start the log of a vault from before it, with a checkpoint of the
/// members as they are now (their keys checked against our pins).
async fn start_log(vault_id: String) {
    let Ok(members) = api::get::<Vec<MemberInfo>>(&format!("/vaults/{vault_id}/members")).await
    else {
        return;
    };
    let mut list = Vec::new();
    for m in &members {
        let key = match &m.user.account_key {
            Some(k) => match k.verify() {
                Ok(k) => {
                    let st = step(|c| {
                        engine::check_pin(&mut c.prefs.pins, &m.user.id, &k.fingerprint())
                    });
                    if st == engine::PinStatus::Changed {
                        util::warn("not starting the membership log: a member's key changed");
                        return;
                    }
                    Some(k)
                }
                Err(_) => None,
            },
            None => None,
        };
        list.push((m.user.id.clone(), m.role.clone(), key));
    }
    let entry = step(|c| {
        save_prefs(c);
        let ring = c.replicas.get(&vault_id)?.keyring.clone();
        let body = rules::checkpoint(&vault_id, &ring, &list)?;
        log_entry(c, &vault_id, body)
    });
    let Some(entry) = entry else {
        return;
    };
    if api::post::<_, ()>(
        &format!("/vaults/{vault_id}/log"),
        &AppendLogRequest { entry },
    )
    .await
    .is_ok()
    {
        reload_log(&vault_id).await;
    }
}

/// Owner: pin a member's (new) account key in the log (`Rekey`), with
/// their post-quantum keys (#79).
pub async fn pin_member_key(
    vault_id: &str,
    user: &PublicUser,
    role: Role,
    key: &AccountPublic,
) -> Result<(), String> {
    let kem = super::pq::kem_keys(None, &[], std::slice::from_ref(user)).await?;
    let entry = step(|c| {
        let hybrid = super::pq::takes_hybrid(c)?;
        let member = member_log(c, vault_id).listing(&user.id, role, Some(key), &kem.kem, hybrid);
        Ok::<_, String>(log_entry(c, vault_id, LogBody::Rekey { member }))
    })?;
    let Some(entry) = entry else {
        return Ok(());
    };
    api::post::<_, ()>(
        &format!("/vaults/{vault_id}/log"),
        &AppendLogRequest { entry },
    )
    .await
    .map_err(|e| e.message)?;
    reload_log(vault_id).await;
    Ok(())
}
