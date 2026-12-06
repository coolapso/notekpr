//! Post-quantum keys in the web app (#77, #78; docs/protocol.md §4.1): the
//! app upgrades this browser's device and the account once the server
//! takes them, seals keys to people's checked, pinned KEM keys, and seals
//! its own boxes again once their keys were checked.

use std::collections::BTreeMap;

use leptos::prelude::*;
use notekpr_core::engine::{self, KemKeys};
use notekpr_core::keys::{AccountPublic, VaultKeyring};
use notekpr_core::protocol::*;
use notekpr_sync::pq::{self, Refusal};

use super::{Core, error, save_prefs, step, ui};
use crate::{api, storage, util};

/// Whether to use post-quantum keys with this server: its `/info` lists
/// our KEM. Once one of the person's apps saw it listed (`kem_seen`), a
/// server that stops is refused: an error, so nothing is sealed with
/// X25519 on its word. Not known yet (no `/info`): not used.
pub(crate) fn takes_kem(c: &mut Core) -> Result<bool, String> {
    let Some(info) = ui().server.get_untracked() else {
        return Ok(false);
    };
    let mut seen = c.prefs.kem_seen;
    let on = pq::server_takes_kem(&mut seen, info.takes_kem()).map_err(|e| {
        format!(
            "Security warning: {e}. Nothing is shared or renewed until it does again; tell your administrator."
        )
    })?;
    if seen && !c.prefs.kem_seen {
        c.prefs.kem_seen = true;
        save_prefs(c);
    }
    Ok(on)
}

/// Whether to sign with both halves and put post-quantum keys into
/// membership logs with this server (#79): its `/info` lists hybrid
/// signatures — and our KEM ([`takes_kem`]: the account publishes its
/// post-quantum keys only then, and the server takes an entry with them
/// only once it has them). Once one of the person's apps saw them listed
/// (`hybrid_seen`), a server that stops is refused: an older one would
/// store entries without their second half. Not known yet: not used — or,
/// once one of the person's apps saw them, wait (nothing signed with
/// Ed25519 alone meanwhile).
pub(crate) fn takes_hybrid(c: &mut Core) -> Result<bool, String> {
    let Some(info) = ui().server.get_untracked() else {
        return if c.prefs.hybrid_seen {
            Err(
                "The server isn't answering what it takes yet; please try again in a moment."
                    .into(),
            )
        } else {
            Ok(false)
        };
    };
    let kem = takes_kem(c)?;
    let mut seen = c.prefs.hybrid_seen;
    let on = pq::server_takes_hybrid(&mut seen, info.takes_hybrid()).map_err(|e| {
        format!(
            "Security warning: {e}. Nothing is shared or changed in vaults until it does again; tell your administrator."
        )
    })?;
    if seen && !c.prefs.hybrid_seen {
        c.prefs.hybrid_seen = true;
        if c.prefs.hybrid_seen_at == 0 {
            c.prefs.hybrid_seen_at = js_sys::Date::now() as i64;
        }
        save_prefs(c);
    }
    // Noted in this browser too, at once: a save the server refuses, or
    // older settings it hands over, mustn't make "first" later.
    if seen {
        let at = hybrid_seen_at(c);
        if at > 0 && storage::hybrid_seen_at(&c.user_id) != Some(at) {
            storage::set_hybrid_seen_at(&c.user_id, at);
        }
    }
    Ok(on && kem)
}

/// When one of the person's apps first saw the server take hybrid
/// signatures (#79; ms, 0: none has): the earlier of what the synced
/// settings say and this browser's own note of it.
pub(crate) fn hybrid_seen_at(c: &Core) -> i64 {
    let synced = c.prefs.hybrid_seen_at;
    match storage::hybrid_seen_at(&c.user_id) {
        Some(here) if here > 0 && (synced == 0 || here < synced) => here,
        _ => synced,
    }
}

/// What checking people's post-quantum keys gave ([`check`]).
#[derive(Default)]
pub(crate) struct KemCheck {
    pub kem: KemKeys,
    /// Whom nothing may be sealed to (their keys changed or went missing
    /// since pinned): left out, as for a changed account key.
    pub refused: Vec<(String, Refusal)>,
    /// Pins the check made, not kept yet ([`keep`]).
    new_pins: BTreeMap<String, String>,
}

impl KemCheck {
    pub(crate) fn refuses(&self, user_id: &str) -> bool {
        self.refused.iter().any(|(id, _)| id == user_id)
    }
}

/// The KEM keys to seal keys to these people with: `members` of `vault`
/// (their keys in one request) and `others` (one each), whose account keys
/// the caller checked against their pins. Theirs are checked with those
/// and pinned ([`keep`] keeps the pins); ours is added. Where the vault's
/// membership log has someone's post-quantum keys, those (#79), which the
/// server must show too. With a server that doesn't take KEM keys: none.
pub(crate) async fn check(
    vault: Option<&str>,
    members: &[PublicUser],
    others: &[PublicUser],
) -> Result<KemCheck, String> {
    if !step(takes_kem)? {
        return Ok(KemCheck::default());
    }
    let uid = step(|c| c.user_id.clone());
    let mut shown: BTreeMap<String, AccountPqKeys> = BTreeMap::new();
    if let Some(v) = vault.filter(|_| !members.is_empty()) {
        let all: Vec<AccountPqKeys> = api::get(&format!("/vaults/{v}/pq-keys"))
            .await
            .map_err(|e| e.message)?;
        shown.extend(all.into_iter().map(|k| (k.user_id.clone(), k)));
    }
    for u in others.iter().filter(|u| u.id != uid) {
        if let Some(k) = shown_keys(&u.id).await? {
            shown.insert(u.id.clone(), k);
        }
    }
    let people: Vec<(String, AccountPublic)> = members
        .iter()
        .chain(others)
        .filter(|u| u.id != uid)
        .filter_map(|u| {
            let k = u.account_key.as_ref()?;
            (k.user_id == u.id).then(|| Some((u.id.clone(), k.verify().ok()?)))?
        })
        .collect();
    Ok(step(|c| {
        let mut pins = c.prefs.pq_pins.clone();
        let log = vault.and_then(|v| c.member_logs.get(v));
        let (mut kem, refused) = pq::kem_keys(
            &mut pins,
            people.iter().map(|(id, a)| {
                let logged = log.and_then(|l| l.pq_of(id, a));
                (id.as_str(), a, shown.get(id), logged)
            }),
        );
        if let Some(a) = &c.account {
            kem.insert_own(&c.user_id, a);
        }
        let new_pins = pins
            .into_iter()
            .filter(|(k, _)| !c.prefs.pq_pins.contains_key(k))
            .collect();
        for (id, why) in &refused {
            error(format!(
                "Not sharing keys with someone ({id}): their post-quantum keys {} since they were pinned. The server may be trying to read what they're given; tell your administrator.",
                match why {
                    Refusal::Changed => "changed",
                    Refusal::Missing => "are missing",
                    Refusal::Invalid => "don't check out",
                }
            ));
        }
        KemCheck {
            kem,
            refused,
            new_pins,
        }
    }))
}

/// Keep the pins a [`check`] made (in the synced settings).
pub(crate) fn keep(checked: &KemCheck) {
    if checked.new_pins.is_empty() {
        return;
    }
    step(|c| {
        for (k, v) in &checked.new_pins {
            c.prefs
                .pq_pins
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }
        save_prefs(c);
    });
}

/// [`check`] and [`keep`] at once.
pub(crate) async fn kem_keys(
    vault: Option<&str>,
    members: &[PublicUser],
    others: &[PublicUser],
) -> Result<KemCheck, String> {
    let checked = check(vault, members, others).await?;
    keep(&checked);
    Ok(checked)
}

/// Just ours: for a new vault.
pub(crate) fn own(c: &mut Core) -> Result<KemKeys, String> {
    let mut kem = KemKeys::none();
    if takes_kem(c)?
        && let Some(a) = &c.account
    {
        kem.insert_own(&c.user_id, a);
    }
    Ok(kem)
}

/// Key pairs a log or an owner proof gives people (#79) against ours and
/// our pins (`memberlog::check_pq_pins`), keeping the new pins. `Err`: who
/// has other keys than pinned.
pub(crate) fn check_bindings<'a>(
    c: &mut Core,
    bindings: impl IntoIterator<Item = notekpr_core::memberlog::PqBinding<'a>>,
) -> Result<(), String> {
    let a = c.account.as_ref().ok_or("no account keys on this device")?;
    let (public, pq) = (a.public(), a.pq_public());
    let mut pq_pins = c.prefs.pq_pins.clone();
    let changed = notekpr_core::memberlog::check_pq_pins(
        bindings,
        (&c.user_id, &public, &pq),
        &c.prefs.pins,
        &mut pq_pins,
    )?;
    if changed {
        c.prefs.pq_pins = pq_pins;
        save_prefs(c);
    }
    Ok(())
}

/// Whether what failed a check (an owner proof) may be a server from before
/// hybrid signatures still answering during an update, which rebuilds
/// proofs without what it doesn't know (#79): asked again, `/info` doesn't
/// list them, though one of our apps saw them listed. Wait and try again
/// then, rather than raise an alarm.
pub(crate) async fn draining_older_server() -> bool {
    let seen = step(|c| c.prefs.hybrid_seen);
    match api::get::<ServerInfo>("/info").await {
        Ok(info) => seen && !info.takes_hybrid(),
        Err(_) => false,
    }
}

/// Someone's post-quantum keys as the server shows them, if they check out
/// with their account key (as shown, self-signed) and are the ones pinned
/// for them (#79): what a second half of their signature is checked with.
/// `None`: not pinned, not shown, or not those.
pub(crate) async fn pinned_keys(user: &PublicUser) -> Option<notekpr_core::keys::AccountPq> {
    let pin = step(|c| c.prefs.pq_pins.get(&user.id).cloned())?;
    let key = user
        .account_key
        .as_ref()
        .filter(|k| k.user_id == user.id)?
        .verify()
        .ok()?;
    let pq = shown_keys(&user.id).await.ok()??.verify(&key).ok()?;
    (pq.pin() == pin).then_some(pq)
}

/// After accepting someone's changed account key (they reset their
/// account): pin their new post-quantum keys too, as the server shows them
/// and their new account key vouches for them; the pin made with their old
/// account would refuse them otherwise.
pub(crate) async fn repin(user: &PublicUser) -> Result<(), String> {
    let Some(key) = user
        .account_key
        .as_ref()
        .filter(|k| k.user_id == user.id)
        .and_then(|k| k.verify().ok())
    else {
        return Ok(());
    };
    let pq = shown_keys(&user.id)
        .await?
        .filter(|k| k.user_id == user.id)
        .and_then(|k| k.verify(&key).ok());
    if let Some(pq) = pq {
        step(|c| {
            c.prefs.pq_pins.insert(user.id.clone(), pq.pin());
            save_prefs(c);
        });
    }
    Ok(())
}

/// Someone's post-quantum keys as the server shows them (`None`: none, or
/// not shown to us).
pub(crate) async fn shown_keys(user_id: &str) -> Result<Option<AccountPqKeys>, String> {
    match api::get(&format!("/users/{user_id}/pq-keys")).await {
        Ok(k) => Ok(k),
        Err(e) if e.status == 404 => Ok(None),
        Err(e) => Err(e.message),
    }
}

/// Whether the server has this account's post-quantum keys (#79): device
/// approvals and recovery updates are then signed with both halves, which
/// the server checks with them. Keys shown that aren't ours count as none
/// ([`publish`] refuses them).
pub(crate) async fn published() -> Result<bool, String> {
    let Some((uid, public, ours)) = step(|c| {
        let a = c.account.as_ref()?;
        Some((c.user_id.clone(), a.public(), a.pq_public()))
    }) else {
        return Ok(false);
    };
    published_for(&uid, &public, &ours).await
}

/// [`published`] for an account secret not in the state yet (recovery).
pub(crate) async fn published_for(
    uid: &str,
    public: &AccountPublic,
    ours: &notekpr_core::keys::AccountPq,
) -> Result<bool, String> {
    Ok(shown_keys(uid)
        .await?
        .and_then(|k| k.verify(public).ok())
        .as_ref()
        == Some(ours))
}

/// Bring the account and this browser's device up to post-quantum keys
/// (#77, #78), once the server takes them; every step can be repeated:
///
/// 1. the account's KEM and ML-DSA keys, published once (derived from the
///    account secret: what the server shows for us must be them);
/// 2. this device's KEM key: made, saved and read back under a lock all of
///    this browser's tabs share (they share the device), then sent with the
///    account secret sealed to it; a retry sends the saved one;
/// 3. one's own boxes of the vaults and notes open, sealed again
///    ([`reseal_all`]; those opened later are as their keys are checked:
///    [`reseal_vault`], [`reseal_note`]);
/// 4. once a day, everyone pinned already gets their post-quantum keys
///    pinned too, while their account keys can still vouch for them.
///
/// Called while it runs (a reconnect, the server writable again), it runs
/// once more after.
pub(crate) async fn upgrade() {
    if UPGRADING.get() != Upgrading::Idle {
        UPGRADING.set(Upgrading::Again);
        return;
    }
    UPGRADING.set(Upgrading::Running);
    let _running = Running;
    loop {
        upgrade_once().await;
        if UPGRADING.get() != Upgrading::Again {
            break;
        }
        UPGRADING.set(Upgrading::Running);
    }
}

async fn upgrade_once() {
    match step(takes_kem) {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            error(e);
            return;
        }
    }
    if let Err(e) = publish().await {
        error(e);
        return;
    }
    if let Err(e) = upgrade_device().await {
        util::warn(&format!("this device's keys weren't upgraded: {e}"));
    }
    let uid = step(|c| c.user_id.clone());
    if RESEALED.with_borrow(|r| r.as_ref() != Some(&uid)) {
        RESEALED.set(Some(uid.clone()));
        if let Err(e) = reseal_all().await {
            RESEALED.set(None);
            util::warn(&format!("your keys weren't all sealed again: {e}"));
        }
    }
    let day = 24.0 * 3600.0 * 1000.0;
    if storage::pq_swept_at(&uid).is_none_or(|t| t < js_sys::Date::now() - day) {
        if let Err(e) = pin_everyone().await {
            util::warn(&format!("post-quantum keys not pinned: {e}"));
        } else {
            storage::set_pq_swept_at(&uid, js_sys::Date::now());
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Upgrading {
    Idle,
    Running,
    /// Running, and called again meanwhile.
    Again,
}

thread_local! {
    static UPGRADING: std::cell::Cell<Upgrading> = const { std::cell::Cell::new(Upgrading::Idle) };
    /// Whose own boxes this page sealed again ([`reseal_all`]), with none
    /// failing since ([`reseal_vault`], [`reseal_note`]): the next upgrade
    /// sweeps again otherwise.
    static RESEALED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// How many times [`reconnected`] asked for `/info`.
    static INFO_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        UPGRADING.set(Upgrading::Idle);
    }
}

/// Our own boxes of every vault and shared note this page has open, sealed
/// again: those opened before the server took KEM keys, or while it refused
/// changes. Each with the keys checked when it was opened; one no longer
/// ours has nothing to seal.
async fn reseal_all() -> Result<(), String> {
    let (vaults, notes) = step(|c| {
        let vaults: Vec<(String, VaultKeyring)> = c
            .replicas
            .iter()
            .filter(|(_, r)| r.member)
            .map(|(id, r)| (id.clone(), r.keyring.clone()))
            .collect();
        let notes: Vec<(String, String)> = c
            .replicas
            .iter()
            .filter(|(_, r)| !r.member)
            .flat_map(|(v, r)| r.doc_keys.keys().map(|n| (v.clone(), n.clone())))
            .collect();
        (vaults, notes)
    });
    let mut done = Ok(());
    for (vault, ring) in vaults {
        let keys = api::get::<VaultKeysResponse>(&format!("/vaults/{vault}/keys")).await;
        let sealed = match keys {
            Ok(keys) => reseal_vault_now(vault, keys, ring).await,
            Err(e) if e.status == 404 => Ok(()),
            Err(e) => Err(e.message),
        };
        if sealed.is_err() {
            done = sealed;
        }
    }
    for (vault, note) in notes {
        let keys =
            api::get::<ObjectKeysResponse>(&format!("/vaults/{vault}/objects/{note}/keys")).await;
        let sealed = match keys {
            Ok(keys) => reseal_note_now(vault, keys).await,
            Err(e) if e.status == 404 => Ok(()),
            Err(e) => Err(e.message),
        };
        if sealed.is_err() {
            done = sealed;
        }
    }
    done
}

/// The live connection is open again: the server may have been updated
/// meanwhile, so its `/info` again, then [`upgrade`] (it may take
/// post-quantum keys now), which repeats nothing already done.
pub(crate) async fn reconnected() {
    // The latest reconnect's answer wins, whichever comes last.
    let asked = INFO_ASKED.get() + 1;
    INFO_ASKED.set(asked);
    if let Ok(i) = api::get::<ServerInfo>("/info").await
        && INFO_ASKED.get() == asked
    {
        ui().server.set(Some(i));
    }
    upgrade().await;
}

/// The account's post-quantum keys, published once (derived from the
/// account secret: what the server shows for us must be them).
pub(crate) async fn publish() -> Result<(), String> {
    let Some((uid, ours, public, request)) = step(|c| {
        let a = c.account.as_ref()?;
        Some((
            c.user_id.clone(),
            a.pq_public(),
            a.public(),
            engine::pq_keys(a, &c.user_id),
        ))
    }) else {
        return Ok(());
    };
    match shown_keys(&uid).await? {
        Some(k) if k.verify(&public).ok().as_ref() == Some(&ours) => Ok(()),
        Some(_) => Err(
            "Security warning: the server shows other post-quantum keys for your account than yours. It may have been tampered with; tell your administrator.".into(),
        ),
        None => api::put::<_, ()>("/me/pq-keys", &request)
            .await
            .map_err(|e| e.message),
    }
}

async fn upgrade_device() -> Result<(), String> {
    let Some(uid) = step(|c| c.device_id.as_ref().map(|_| c.user_id.clone())) else {
        return Ok(());
    };
    // All of this browser's tabs share the device: one makes its key, the
    // others use it. Without Web Locks that can't be made sure of: the
    // device keeps its key as it is.
    let lock = super::session::device_lock(&uid);
    let done = util::with_lock(&lock, async move {
        // Made once, by whichever tab comes first; saved and read back
        // before the server hears of it.
        let mut rec = storage::device(&uid).ok_or("this device's keys are missing")?;
        if rec.kem_seed.is_none() {
            let kem = notekpr_core::keys::DeviceKem::generate();
            rec.kem_seed = Some(notekpr_core::b64::encode(&kem.seed));
            storage::set_device(&uid, &rec);
            let back = storage::device(&uid);
            if back.as_ref().and_then(|b| b.kem_seed.as_ref()) != rec.kem_seed.as_ref() {
                return Err("this device's new key couldn't be saved".into());
            }
        }
        let device = rec
            .device_key()
            .ok_or("this device's keys are unreadable")?;
        let devices: Vec<DeviceInfo> = api::get("/devices").await.map_err(|e| e.message)?;
        let listed = devices.iter().find(|d| d.id == rec.device_id);
        match listed.and_then(|d| d.kem_public.as_deref()) {
            Some(k) if Some(k) == device.kem_public() => Ok(()),
            Some(_) => Err(
                "the server has another post-quantum key for this device than the one it made"
                    .into(),
            ),
            None => {
                // Our post-quantum keys were published just before
                // (`upgrade_once`): the approval has both halves (#79).
                let req = step(|c| {
                    let a = c.account.as_ref().ok_or("no account keys")?;
                    engine::upgrade_device(a, &c.user_id, &rec.device_id, &device, true)
                        .map_err(|e| e.to_string())
                })?;
                api::put::<_, ()>(&format!("/devices/{}/kem", rec.device_id), &req)
                    .await
                    .map_err(|e| e.message)
            }
        }
    })
    .await;
    done.unwrap_or_else(|| Err("this browser can't coordinate its tabs (no Web Locks)".into()))
}

/// Fetch and pin the post-quantum keys of everyone whose account key is
/// pinned (members of our vaults, people notes are shared with or from),
/// vouched for by those pinned keys.
async fn pin_everyone() -> Result<(), String> {
    let (uid, pinned) = step(|c| (c.user_id.clone(), c.prefs.pins.clone()));
    let mut people = Vec::new();
    for (id, fingerprint) in pinned.into_iter().filter(|(id, _)| *id != uid) {
        let user: PublicUser = match api::get(&format!("/users/{id}")).await {
            Ok(u) => u,
            Err(e) if e.status == 404 => continue,
            Err(e) => return Err(e.message),
        };
        let same = user
            .account_key
            .as_ref()
            .filter(|k| k.user_id == id)
            .and_then(|k| k.verify().ok())
            .is_some_and(|k| k.fingerprint() == fingerprint);
        if same {
            people.push(user);
        }
    }
    kem_keys(None, &[], &people).await.map(|_| ())
}

/// Seal our own boxes of a vault's keys still sealed with X25519 alone
/// again, to our KEM key: only those holding keys of `ring`, which the
/// vault's membership log checked. In the background; failing changes
/// nothing, and is tried again the next time.
pub(crate) fn reseal_vault(vault: String, keys: VaultKeysResponse, ring: VaultKeyring) {
    leptos::task::spawn_local(async move {
        if let Err(e) = reseal_vault_now(vault, keys, ring).await {
            RESEALED.set(None);
            util::warn(&format!("your keys weren't sealed again: {e}"));
        }
    });
}

async fn reseal_vault_now(
    vault: String,
    keys: VaultKeysResponse,
    ring: VaultKeyring,
) -> Result<(), String> {
    let uid = step(|c| c.user_id.clone());
    if !engine::vault_keys_to_reseal(&uid, &keys) {
        return Ok(());
    }
    let made = step(|c| {
        if !takes_kem(c)? {
            return Ok(None);
        }
        let a = c.account.as_ref().ok_or("no account keys")?;
        let own =
            engine::reseal_vault_keys(a, &c.user_id, &vault, &keys).map_err(|e| e.to_string())?;
        checked(own, |e| {
            notekpr_core::keys::unwrap_vault_key(a, &e.envelope, &vault, e.epoch, &c.user_id)
                .ok()
                .and_then(|k| Some(ring.get(e.epoch)?.0 == k.0))
                == Some(true)
        })
    });
    match made? {
        Some(own) => api::put::<_, ()>(&format!("/vaults/{vault}/keys/own"), &own)
            .await
            .map_err(|e| e.message),
        None => Ok(()),
    }
}

/// [`reseal_vault`] for a note shared with us, once its key was checked
/// (the owner's grant): the keyring we keep for it.
pub(crate) fn reseal_note(vault: String, keys: ObjectKeysResponse) {
    leptos::task::spawn_local(async move {
        if let Err(e) = reseal_note_now(vault, keys).await {
            RESEALED.set(None);
            util::warn(&format!("your keys weren't sealed again: {e}"));
        }
    });
}

async fn reseal_note_now(vault: String, keys: ObjectKeysResponse) -> Result<(), String> {
    let uid = step(|c| c.user_id.clone());
    if !engine::note_keys_to_reseal(&uid, &keys) {
        return Ok(());
    }
    let note = keys.object_id.clone();
    let made = step(|c| {
        if !takes_kem(c)? {
            return Ok(None);
        }
        let ring = c
            .replicas
            .get(&vault)
            .filter(|r| !r.member)
            .and_then(|r| r.doc_keys.get(&note))
            .ok_or("the note's key isn't checked")?;
        let a = c.account.as_ref().ok_or("no account keys")?;
        let own =
            engine::reseal_note_keys(a, &c.user_id, &vault, &keys).map_err(|e| e.to_string())?;
        let scope = notekpr_core::keys::object_scope(&vault, &note);
        checked(own, |e| {
            notekpr_core::keys::unwrap_vault_key(a, &e.envelope, &scope, e.epoch, &c.user_id)
                .ok()
                .and_then(|k| Some(ring.get(e.epoch)?.0 == k.0))
                == Some(true)
        })
    });
    match made? {
        Some(own) => {
            let path = format!("/vaults/{vault}/objects/{note}/keys/own");
            api::put::<_, ()>(&path, &own).await.map_err(|e| e.message)
        }
        None => Ok(()),
    }
}

/// `own`, if every box in it holds a key as checked (`holds`).
fn checked(
    own: Option<OwnKeysRequest>,
    holds: impl Fn(&OwnKeyEnvelope) -> bool,
) -> Result<Option<OwnKeysRequest>, String> {
    match own {
        Some(o) if !o.envelopes.iter().all(holds) => {
            Err("a key the server holds for you isn't the one checked".into())
        }
        o => Ok(o),
    }
}
