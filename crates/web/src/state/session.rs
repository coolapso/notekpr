//! Signing in: login, first-device setup, device enrollment and recovery,
//! sign-out, "forget this browser", and entering the app.

use super::*;

// ------------------------------------------------------------------ boot

pub fn device_name() -> String {
    let ua = util::window().navigator().user_agent().unwrap_or_default();
    let browser = if crate::desktop::is_desktop() {
        "notekpr app"
    } else if ua.contains("Firefox/") {
        "Firefox"
    } else if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Chrome/") || ua.contains("Chromium/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        "Browser"
    };
    let os = if ua.contains("Android") {
        "Android"
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        "iOS"
    } else if ua.contains("Mac OS") {
        "macOS"
    } else if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        "unknown OS"
    };
    format!("{browser} on {os}")
}

pub async fn boot() {
    let ui = ui();
    // The desktop app: its server, first (crate::desktop).
    if crate::desktop::is_desktop() {
        match crate::desktop::refresh().await {
            Ok(info) => {
                ui.desktop.set(info.status.clone());
                crate::desktop::watch(super::desktop_status);
                if info.server.is_none() {
                    ui.phase.set(Phase::Connect { error: None });
                    return;
                }
                // Notes only on this computer: the app's own server runs
                // before anything asks it something.
                if info.this_computer
                    && let Err(e) = crate::desktop::local_start().await
                {
                    ui.phase.set(Phase::Fatal(e));
                    return;
                }
            }
            Err(e) => {
                ui.phase
                    .set(Phase::Fatal(format!("The app didn't answer: {e}")));
                return;
            }
        }
    }
    api::on_outdated(|| {
        let ui = self::ui();
        if !ui.outdated.get_untracked() {
            ui.outdated.set(true);
            step(super::sync::outdated);
        }
    });
    // Any request refused because the server holds changes back: nothing
    // more is sent until then (`sync::set_held`).
    api::on_held(|retry_after, suspended| {
        step(|c| super::sync::set_held(c, retry_after, suspended))
    });
    api::on_unauthorized(|| {
        let ui = self::ui();
        if ui.phase.get_untracked() != (Phase::SignedOut { error: None }) {
            // The stored offline data holds this dead session's token.
            offline::signed_out(&step(|c| c.user_id.clone()));
            sign_out_local(Some("Your session ended. Please sign in again.".into()));
            // The server may have changed meanwhile (e.g. a demo started over).
            leptos::task::spawn_local(async {
                if let Ok(i) = api::get::<ServerInfo>("/info").await {
                    self::ui().server.set(Some(i));
                }
            });
        }
    });
    match api::get::<ServerInfo>("/info").await {
        Ok(i) => ui.server.set(Some(i)),
        Err(e) => {
            if e.is_unreachable()
                && let Some(t) = storage::token()
                && let Some(b) = offline::for_token(&t)
            {
                api::set_token(Some(t));
                offline::start(b).await;
                return;
            }
            // The desktop app: which server, and the way to its other
            // accounts (it never moves to one by itself).
            if e.is_unreachable()
                && let Some(server) = crate::desktop::server()
            {
                ui.phase.set(Phase::Connect {
                    error: Some(format!(
                        "notekpr can't reach {server}. The server may be down or have moved, or this computer may be offline."
                    )),
                });
                return;
            }
            ui.phase
                .set(Phase::Fatal(format!("Cannot reach the server: {e}")));
            return;
        }
    }
    let loc = util::window().location();
    if loc.pathname().unwrap_or_default() == "/auth/complete" {
        complete_oidc().await;
        return;
    }
    let Some(token) = storage::token() else {
        ui.phase.set(Phase::SignedOut { error: None });
        return;
    };
    api::set_token(Some(token));
    after_login().await;
}

pub(super) fn fragment_param(frag: &str, key: &str) -> Option<String> {
    frag.trim_start_matches('#').split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| {
            js_sys::decode_uri_component(v)
                .ok()
                .and_then(|s| s.as_string())
                .unwrap_or_else(|| v.to_string())
        })
    })
}

pub(super) async fn complete_oidc() {
    let ui = ui();
    let loc = util::window().location();
    let frag = loc.hash().unwrap_or_default();
    // Remove the one-time code from the address bar and history right away.
    let _ = util::window()
        .history()
        .map(|h| h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some("/")));
    if let Some(err) = fragment_param(&frag, "error") {
        let msg = match err.as_str() {
            "account_disabled" => "This account has been disabled by an administrator.".to_string(),
            "access_denied" => "Sign-in was cancelled.".to_string(),
            "login_expired" => "The sign-in took too long. Please try again.".to_string(),
            "no_new_accounts" => "This server isn't accepting new accounts right now.".to_string(),
            _ => "Sign-in failed. Please try again.".to_string(),
        };
        ui.phase.set(Phase::SignedOut { error: Some(msg) });
        return;
    }
    let Some(code) = fragment_param(&frag, "code") else {
        ui.phase.set(Phase::SignedOut { error: None });
        return;
    };
    let return_to = fragment_param(&frag, "return_to").unwrap_or_else(|| "/".into());
    match api::post::<_, SessionResponse>(
        "/auth/exchange",
        &ExchangeRequest {
            code,
            code_verifier: None,
        },
    )
    .await
    {
        Ok(s) => {
            storage::set_token(&s.token);
            api::set_token(Some(s.token));
            if return_to.starts_with('/') && !return_to.starts_with("//") {
                let _ = util::window().history().map(|h| {
                    h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&return_to))
                });
                ui.route.set(current_route());
            }
            after_login().await;
        }
        Err(e) => ui.phase.set(Phase::SignedOut {
            error: Some(format!("Sign-in failed: {e}")),
        }),
    }
}

pub async fn dev_login(username: String) {
    let ui = ui();
    match api::post::<_, SessionResponse>(
        "/auth/dev-login",
        &DevLoginRequest {
            username,
            display_name: None,
        },
    )
    .await
    {
        Ok(s) => signed_in(s).await,
        Err(e) => ui.phase.set(Phase::SignedOut {
            error: Some(e.message),
        }),
    }
}

/// A new session (any way of signing in): keep it, and go on.
pub async fn signed_in(s: SessionResponse) {
    storage::set_token(&s.token);
    api::set_token(Some(s.token));
    after_login().await;
}

/// What the desktop app's Markdown folder is handed: this device as this
/// window keeps it, the account key it was approved for, and the session
/// (docs/desktop.md). None before the device is set up.
pub fn desktop_handoff(c: &Core) -> Option<crate::desktop::Handoff> {
    let me = c.me.as_ref()?;
    let rec = storage::device(&c.user_id)?;
    if c.device_id.as_deref() != Some(rec.device_id.as_str()) {
        return None;
    }
    let account = rec
        .account()
        .or_else(|| Some(c.account.as_ref()?.public()))?;
    Some(crate::desktop::Handoff {
        user_id: c.user_id.clone(),
        display_name: me.user.display_name.clone(),
        device_id: rec.device_id,
        device_secret: rec.secret,
        device_kem_seed: rec.kem_seed,
        account: notekpr_core::b64::encode(&[account.sign_public, account.enc_public].concat()),
        token: storage::token()?,
        expires_at: me.session.expires_at,
    })
}

/// The desktop app's "Sign in": through the system browser, back to the
/// app ([`crate::desktop::sign_in`]).
pub async fn desktop_sign_in() -> Result<(), String> {
    let s = crate::desktop::sign_in().await?;
    signed_in(s).await;
    Ok(())
}

/// Notes only on this computer: the app's own server gives the session
/// ([`crate::desktop::local_session`]); there is nothing to sign in to.
pub async fn desktop_local_sign_in() -> Result<(), String> {
    let s = crate::desktop::local_session().await?;
    signed_in(s).await;
    Ok(())
}

pub async fn after_login() {
    let ui = ui();
    ui.phase.set(Phase::Loading);
    let me = match api::get::<MeResponse>("/me").await {
        Ok(m) => m,
        Err(e) if e.status == 401 => {
            sign_out_local(None);
            return;
        }
        Err(e) => {
            if e.is_unreachable()
                && let Some(b) = storage::token().and_then(|t| offline::for_token(&t))
            {
                offline::start(b).await;
                return;
            }
            ui.phase
                .set(Phase::Fatal(format!("Cannot load your account: {e}")));
            return;
        }
    };
    ui.user.set(Some(me.user.clone()));
    let uid = me.user.id.clone();
    let has_key = me.account_key.is_some();
    let server = ui.server.get_untracked();
    step(|c| {
        c.user_id = uid.clone();
        c.me = Some(me.clone());
        offline::note(c, |b| {
            b.me = Some(me);
            b.token = storage::token().unwrap_or_default();
            b.server = server;
        });
    });
    if !has_key {
        ui.phase.set(Phase::Setup);
        return;
    }
    if let Some(rec) = storage::device(&uid) {
        match api::get::<DeviceEnvelope>(&format!("/devices/{}/envelope", rec.device_id)).await {
            Ok(env) => match unlock_with_current(&uid, &rec, &env.account_envelope) {
                Unlock::Unlocked => {
                    // A setup interrupted before its recovery key was confirmed.
                    if let Some(key) = unconfirmed_recovery_key(&uid).await {
                        ui.phase.set(Phase::ShowRecovery { key });
                        return;
                    }
                    enter_ready().await;
                    return;
                }
                Unlock::WrongAccount => {
                    ui.phase.set(Phase::Fatal(wrong_account()));
                    return;
                }
                Unlock::Unreadable => {
                    // Only the record this tried, unchanged since (another
                    // tab may have just upgraded it): never a newer one.
                    if same_record(storage::device(&uid).as_ref(), &rec) {
                        storage::clear_device(&uid);
                    }
                }
            },
            Err(e) if e.status == 409 => {
                show_pending(&uid, rec);
                return;
            }
            // Only the server's explicit answer: a 404 from a misrouted proxy
            // must never delete the device key.
            Err(e) if e.status == 404 && e.code == "device_revoked" => {
                offline::forget(&uid).await;
                storage::clear_device(&uid);
            }
            Err(e) => {
                ui.phase
                    .set(Phase::Fatal(format!("Cannot check this device: {e}")));
                return;
            }
        }
    }
    ui.phase.set(Phase::Enroll {
        pending: None,
        error: None,
    });
}

/// The recovery key of an interrupted setup, if it really opens this account
/// (checked against the server's recovery envelope; a stale one is dropped).
pub(super) async fn unconfirmed_recovery_key(uid: &str) -> Option<String> {
    let key = storage::pending_recovery(uid)?;
    let rk = RecoveryKey::parse(&key).ok();
    let env = api::get::<RecoveryEnvelope>("/me/recovery").await.ok()?;
    let mine = step(|c| c.account.as_ref().map(|a| a.public()))?;
    let opens = rk
        .and_then(|rk| rk.unwrap_account(&env.recovery_envelope, uid).ok())
        .is_some_and(|a| a.public() == mine);
    if !opens {
        storage::clear_pending_recovery(uid);
    }
    opens.then_some(key)
}

pub(super) enum Unlock {
    Unlocked,
    /// Not for this device (or the record is damaged).
    Unreadable,
    /// A valid secret, but of another account key than this device was
    /// approved for: someone (possibly the server) substituted keys.
    WrongAccount,
}

pub(super) fn wrong_account() -> String {
    format!(
        "The server sent {} keys of a different account than the one it was approved for. This can mean the server was tampered with. Nothing was decrypted with them; check your devices from another device before signing in here again.",
        crate::desktop::here()
    )
}

/// The account key the server publishes for us, checked.
pub(super) fn published_account(c: &Core, uid: &str) -> Option<AccountPublic> {
    let key = c.me.as_ref()?.account_key.as_ref()?;
    engine::published_account(uid, key).ok()
}

pub(super) fn unlock_with_device(uid: &str, rec: &DeviceRecord, envelope: &[u8]) -> Unlock {
    let Some(dev) = rec.device_key() else {
        return Unlock::Unreadable;
    };
    let Ok(acct) = dev.unwrap_account(envelope, uid, &rec.device_id) else {
        return Unlock::Unreadable;
    };
    // Pinned when the approval code was shown; records from before pinning
    // pin the published key now.
    let Some(expected) = rec
        .account()
        .or_else(|| step(|c| published_account(c, uid)))
    else {
        return Unlock::WrongAccount;
    };
    if engine::check_approved_account(&acct, &expected).is_err() {
        return Unlock::WrongAccount;
    }
    if rec.account.is_none() {
        pin_device(uid, &rec.device_id, &expected);
    }
    step(|c| {
        offline::note(c, |b| {
            b.device_id = rec.device_id.clone();
            b.envelope = envelope.to_vec();
        });
        c.account = Some(acct);
        c.device_id = Some(rec.device_id.clone());
    });
    Unlock::Unlocked
}

/// The Web Lock this browser's tabs take to change the device's record
/// ([`storage::device`]) after reading it.
pub(super) fn device_lock(uid: &str) -> String {
    format!("notekpr-device-{uid}")
}

/// Pin `account` in this device's record as it is now, not as this tab
/// read it: another tab may have given the device its KEM key meanwhile
/// (#77), which writing back an older copy would lose. Under the device's
/// lock; without Web Locks devices don't get KEM keys, so directly.
fn pin_device(uid: &str, device_id: &str, account: &AccountPublic) {
    fn pin(uid: &str, device_id: &str, account: &AccountPublic) {
        if let Some(mut now) =
            storage::device(uid).filter(|r| r.device_id == device_id && r.account.is_none())
        {
            now.pin(account);
            storage::set_device(uid, &now);
        }
    }
    let (uid, device_id, account) = (uid.to_string(), device_id.to_string(), account.clone());
    leptos::task::spawn_local(async move {
        let (u, d, a) = (uid.clone(), device_id.clone(), account.clone());
        let locked = util::with_lock(&device_lock(&uid), async move { pin(&u, &d, &a) }).await;
        if locked.is_none() {
            pin(&uid, &device_id, &account);
        }
    });
}

/// [`unlock_with_device`], and if that fails, again with this device's
/// record as it is now if it changed meanwhile: another tab may have just
/// given the device its KEM key and the server sealed the envelope to it
/// (#77), after this one read the record.
pub(super) fn unlock_with_current(uid: &str, rec: &DeviceRecord, envelope: &[u8]) -> Unlock {
    match unlock_with_device(uid, rec, envelope) {
        Unlock::Unreadable => match storage::device(uid) {
            Some(now) if !same_record(Some(&now), rec) && now.device_id == rec.device_id => {
                unlock_with_device(uid, &now, envelope)
            }
            _ => Unlock::Unreadable,
        },
        u => u,
    }
}

fn same_record(a: Option<&DeviceRecord>, b: &DeviceRecord) -> bool {
    a.is_some_and(|a| {
        a.device_id == b.device_id && a.secret == b.secret && a.kem_seed == b.kem_seed
    })
}

pub(super) fn show_pending(uid: &str, mut rec: DeviceRecord) {
    let ui = ui();
    let Some(dev) = rec.device_key() else {
        return;
    };
    // The code covers the account key this browser expects; the approving
    // device shows one computed from the real key.
    let account = match rec.account() {
        Some(a) => a,
        None => {
            let Some(a) = step(|c| published_account(c, uid)) else {
                ui.phase.set(Phase::Fatal(
                    "Your account key on the server failed verification.".into(),
                ));
                return;
            };
            rec.pin(&a);
            storage::set_device(uid, &rec);
            a
        }
    };
    let code =
        engine::verification_code(uid, &rec.device_id, &dev.public, dev.kem_public(), &account)
            .unwrap_or_default();
    ui.phase.set(Phase::Enroll {
        pending: Some((rec.device_id.clone(), code)),
        error: None,
    });
    poll_approval(uid.to_string(), rec);
}

pub(super) fn poll_approval(uid: String, rec: DeviceRecord) {
    leptos::task::spawn_local(async move {
        loop {
            util::sleep(3000).await;
            let ui = ui();
            if !matches!(
                ui.phase.get_untracked(),
                Phase::Enroll {
                    pending: Some(_),
                    ..
                }
            ) {
                return;
            }
            match api::get::<DeviceEnvelope>(&format!("/devices/{}/envelope", rec.device_id)).await
            {
                Ok(env) => {
                    match unlock_with_device(&uid, &rec, &env.account_envelope) {
                        Unlock::Unlocked => {
                            success(format!(
                                "{} was approved.",
                                util::capitalize(crate::desktop::here())
                            ));
                            enter_ready().await;
                        }
                        Unlock::WrongAccount => ui.phase.set(Phase::Fatal(wrong_account())),
                        Unlock::Unreadable => ui.phase.set(Phase::Enroll {
                            pending: None,
                            error: Some("Approval data was invalid.".into()),
                        }),
                    }
                    return;
                }
                Err(e) if e.status == 404 && e.code == "device_revoked" => {
                    storage::clear_device(&uid);
                    ui.phase.set(Phase::Enroll {
                        pending: None,
                        error: Some("The request was declined or removed.".into()),
                    });
                    return;
                }
                Err(_) => {}
            }
        }
    });
}

/// First device: generate keys, show the recovery key.
pub async fn setup_keys() {
    let ui = ui();
    let (uid, setup) = step(|c| (c.user_id.clone(), c.setup.take()));
    let boot = match setup {
        // A previous attempt whose upload failed: send the same keys again.
        Some(b) => b,
        None => {
            // An earlier attempt may have succeeded although its answer got lost.
            if storage::device(&uid).is_some()
                && let Ok(me) = api::get::<MeResponse>("/me").await
                && me.account_key.is_some()
            {
                after_login().await;
                return;
            }
            // The server takes post-quantum keys (#77): from the start.
            let pq = match step(super::pq::takes_kem) {
                Ok(pq) => pq,
                Err(e) => {
                    error(e);
                    return;
                }
            };
            match engine::bootstrap_account(&uid, &device_name(), pq) {
                Ok(b) => b,
                Err(e) => {
                    error(format!("Key generation failed: {e}"));
                    return;
                }
            }
        }
    };
    // Keep this browser's device key before the server holds an account key
    // that only this device can unwrap: a lost answer must not lose it. The
    // recovery key too, until its screen is confirmed.
    let previous = storage::device(&uid);
    storage::set_pending_recovery(&uid, &boot.recovery.to_display());
    storage::set_device(&uid, &{
        let mut r = DeviceRecord::new(&boot.device_id, &boot.device);
        r.pin(&boot.account.public());
        r
    });
    if let Err(e) = api::put::<_, ()>("/me/account-key", &boot.request).await {
        let stored = match api::get::<MeResponse>("/me").await {
            // Our keys did arrive; only the answer was lost.
            Ok(me) if me.account_key.as_ref() == Some(&boot.request.key) => true,
            // Set up meanwhile from elsewhere (e.g. another tab): ours are useless.
            Ok(me) if me.account_key.is_some() => {
                match &previous {
                    Some(p) => storage::set_device(&uid, p),
                    None => storage::clear_device(&uid),
                }
                storage::clear_pending_recovery(&uid);
                after_login().await;
                return;
            }
            _ => false,
        };
        if !stored {
            // Not stored, or we can't tell: retrying sends the same keys.
            step(|c| c.setup = Some(boot));
            error(format!("Could not save your keys: {e}"));
            return;
        }
    }
    let key = boot.recovery.to_display();
    step(|c| {
        c.account = Some(boot.account);
        c.device_id = Some(boot.device_id);
    });
    ui.phase.set(Phase::ShowRecovery { key });
}

/// After the recovery key was saved: create a first vault with a welcome note.
pub async fn finish_setup() {
    storage::clear_pending_recovery(&step(|c| c.user_id.clone()));
    enter(true).await;
}

/// A new account's first vault, with a note of things to try. The quick
/// notes are no vault to the person, and may be made meanwhile
/// (`refresh_vaults` starts that).
async fn first_vault() {
    if step(|c| c.replicas.keys().all(|v| c.is_quick_notes(v)))
        && let Some(v) = crate::actions::create_vault("My notes".into()).await
    {
        let id = crate::actions::create_note_with(&v, "", "Welcome", WELCOME).await;
        if let Some(id) = id {
            navigate(Route::Note(v, id));
        }
    }
}

// Things to try that work in an empty account (crates/web/src/welcome.md).
pub(super) const WELCOME: &str = include_str!("../welcome.md");

/// Register this browser as a new (pending) device and wait for approval.
pub async fn request_approval() {
    let ui = ui();
    let uid = step(|c| c.user_id.clone());
    let pq = match step(super::pq::takes_kem) {
        Ok(pq) => pq,
        Err(e) => {
            ui.phase.set(Phase::Enroll {
                pending: None,
                error: Some(e),
            });
            return;
        }
    };
    let (dev, reg) = engine::new_device(&device_name(), pq);
    // Kept before the server hears of it.
    let rec = DeviceRecord::new(&reg.device_id, &dev);
    storage::set_device(&uid, &rec);
    if let Err(e) = api::post::<_, ()>("/devices", &reg).await {
        ui.phase.set(Phase::Enroll {
            pending: None,
            error: Some(e.message),
        });
        return;
    }
    storage::set_device(&uid, &rec);
    show_pending(&uid, rec);
}

/// Unlock with the recovery key and enroll this browser without another device.
pub async fn recover(input: String) {
    let ui = ui();
    let fail = |m: String| {
        ui.phase.set(Phase::Enroll {
            pending: None,
            error: Some(m),
        })
    };
    let Ok(rk) = RecoveryKey::parse(&input) else {
        fail("That doesn't look like a valid recovery key. Check for typos.".into());
        return;
    };
    let uid = step(|c| c.user_id.clone());
    let env: RecoveryEnvelope = match api::get("/me/recovery").await {
        Ok(e) => e,
        Err(e) => return fail(e.message),
    };
    let account = match rk.unwrap_account(&env.recovery_envelope, &uid) {
        Ok(a) => a,
        Err(_) => return fail("This recovery key does not belong to this account.".into()),
    };
    // The person's apps use post-quantum keys (their synced settings say
    // so): a device without a KEM key isn't unlocked with X25519 alone,
    // whatever the server says now.
    let kem_seen = match synced_kem_seen(&account, &uid).await {
        Ok(seen) => seen,
        Err(e) => return fail(e),
    };
    let pq = match step(super::pq::takes_kem) {
        Ok(pq) => pq,
        Err(e) => return fail(e),
    };
    if kem_seen && !pq {
        return fail(
            "Security warning: your account uses post-quantum keys, but the server no longer says it takes them. Nothing was changed; tell your administrator.".into(),
        );
    }
    // Reuse a pending device of this browser or register a new one: one
    // with a KEM key whenever the server takes them (it may have hidden
    // that when the pending one was registered).
    let mut rec = match storage::device(&uid).filter(|r| !pq || r.kem_seed.is_some()) {
        Some(r) => r,
        None => {
            let (dev, reg) = engine::new_device(&device_name(), pq);
            let rec = DeviceRecord::new(&reg.device_id, &dev);
            storage::set_device(&uid, &rec);
            if let Err(e) = api::post::<_, ()>("/devices", &reg).await {
                return fail(e.message);
            }
            rec
        }
    };
    // Saved before it was registered: if that didn't go through, register
    // these keys now (activating an unknown device would fail every time).
    let known = match api::get::<Vec<DeviceInfo>>("/devices").await {
        Ok(d) => d.iter().any(|d| d.id == rec.device_id),
        Err(e) => return fail(e.message),
    };
    if !known {
        let Some(dev) = rec.device_key() else {
            return fail("Corrupt device record".into());
        };
        let reg = DeviceRegistration {
            device_id: rec.device_id.clone(),
            name: device_name(),
            enc_public: dev.public.to_vec(),
            kem_public: dev.kem_public().map(<[u8]>::to_vec),
        };
        if let Err(e) = api::post::<_, ()>("/devices", &reg).await {
            return fail(e.message);
        }
    }
    // The recovery key opened the real account secret: this is the key to expect.
    rec.pin(&account.public());
    storage::set_device(&uid, &rec);
    let Some(dev) = rec.device_key() else {
        return fail("Corrupt device record".into());
    };
    let hybrid = match super::pq::published_for(&uid, &account.public(), &account.pq_public()).await
    {
        Ok(h) => h,
        Err(e) => return fail(e),
    };
    let req = match engine::approve_device(
        &account,
        &uid,
        &rec.device_id,
        &dev.public,
        dev.kem_public(),
        hybrid,
    ) {
        Ok(r) => r,
        Err(e) => return fail(e.to_string()),
    };
    if let Err(e) = api::post::<_, ()>(&format!("/devices/{}/activate", rec.device_id), &req).await
    {
        return fail(e.message);
    }
    step(|c| {
        c.account = Some(account);
        c.device_id = Some(rec.device_id.clone());
    });
    success(format!(
        "Recovered. {} is now one of your devices.",
        util::capitalize(crate::desktop::here())
    ));
    enter_ready().await;
}

/// Whether the person's synced settings say one of their apps saw the
/// server take post-quantum keys (`kem_seen`). Settings that can't be had
/// or read stop recovery: otherwise a server could withhold them to have a
/// device without a KEM key approved.
async fn synced_kem_seen(
    account: &notekpr_core::keys::AccountSecret,
    uid: &str,
) -> Result<bool, String> {
    let blob = api::get::<PrefsBlob>("/me/prefs")
        .await
        .map_err(|e| format!("Your synced settings couldn't be loaded ({e}); please try again."))?;
    let Some(ct) = blob.ciphertext else {
        return Ok(false);
    };
    let unreadable = || {
        "Security warning: the server sent synced settings your recovery key can't read. Nothing was changed; tell your administrator.".to_string()
    };
    let pt = account.open_private(uid, &ct).map_err(|_| unreadable())?;
    let prefs: serde_json::Value = serde_json::from_slice(&pt).map_err(|_| unreadable())?;
    Ok(prefs.get("kem_seen").and_then(serde_json::Value::as_bool) == Some(true))
}

pub fn sign_out_local(error: Option<String>) {
    let ui = ui();
    storage::clear_token();
    api::set_token(None);
    let (sock, urls) = step(|c| {
        // Unsent changes go to local storage, to be sent after the next sign-in.
        flush_now(c);
        let s = c.socket.take();
        let urls = take_attachment_urls(c, None);
        *c = Core::default();
        (s, urls)
    });
    if let Some(s) = sock {
        s.stop();
    }
    // Decrypted data must not outlive the session.
    revoke_urls(urls);
    crate::knowledge::clear_caches();
    ui.vaults.set(vec![]);
    ui.shared.set(vec![]);
    ui.user.set(None);
    ui.modal.set(None);
    ui.phase.set(Phase::SignedOut { error });
}

pub async fn sign_out() {
    step(flush_now);
    let _ = api::post_empty::<()>("/auth/logout").await;
    // The desktop app's Markdown folder shared the session that just ended.
    crate::desktop::signed_out();
    let uid = step(|c| c.user_id.clone());
    offline::signed_out(&uid);
    sign_out_local(None);
}

/// Sign out and make this browser forget the account: remove this device
/// from the account and delete its key and unsent changes from local storage.
/// Signing in here again needs approval from another device or the recovery key.
pub async fn forget_browser() {
    let unsent = step(|c| {
        flush_now(c);
        c.pending_count()
    });
    let here = crate::desktop::here();
    let mut text = vec![format!(
        "You will be signed out and {here}'s key will be deleted, so opening your notes here again needs approval from another device or your recovery key."
    )];
    if crate::desktop::is_desktop() {
        text.push("The Markdown folder stops too; its files stay where they are.".into());
    }
    // Without another device, the recovery key is the only way back in.
    let others = api::get::<Vec<DeviceInfo>>("/devices")
        .await
        .map(|d| {
            d.iter()
                .filter(|d| !d.current && d.status == DeviceStatus::Active)
                .count()
        })
        .unwrap_or(1);
    if others == 0 {
        text.push("This is your only device: afterwards only your recovery key can open your notes. Without it they are lost for good.".into());
    }
    if unsent > 0 {
        text.push(format!(
            "{unsent} note{} with changes that are not synced yet will lose them.",
            if unsent == 1 { "" } else { "s" }
        ));
    }
    let title = format!("Forget {here}");
    if !crate::ask::confirm(format!("{title}?"))
        .text(text.join("\n\n"))
        .button(title)
        .danger()
        .await
    {
        return;
    }
    let (uid, device) = step(|c| (c.user_id.clone(), c.device_id.clone()));
    // Removing the device also ends its sessions, this one included.
    let removed = match &device {
        Some(d) => match api::delete(&format!("/devices/{d}")).await {
            Ok(()) | Err(api::Error { status: 404, .. }) => true,
            Err(_) => false,
        },
        None => true,
    };
    if !removed || device.is_none() {
        let _ = api::post_empty::<()>("/auth/logout").await;
    }
    sign_out_local(None);
    // The desktop app's Markdown folder too (it asks, in a dialog of the
    // system's).
    crate::desktop::forget_computer();
    // After signing out, which stores unsent changes.
    offline::forget(&uid).await;
    storage::forget_user(&uid);
    crate::cache::forget_user(&uid).await;
    let here = crate::desktop::here();
    if removed {
        success(format!("{} forgot your account.", util::capitalize(here)));
    } else {
        error(format!(
            "{} forgot your keys, but could not remove itself from your devices. Remove it in Settings → Devices on another device.",
            util::capitalize(here)
        ));
    }
}

/// Delete this account on the server, for good (the vaults it owns go for
/// everyone; it leaves the others), and everything this browser keeps of
/// it. `Err`: the server's refusal.
pub async fn delete_account() -> Result<(), String> {
    // Not listening meanwhile: what the server says about it is no news here.
    if let Some(s) = step(|c| c.socket.take()) {
        s.stop();
    }
    if let Err(e) = api::delete("/me").await {
        connect_socket();
        return Err(e.message);
    }
    let uid = step(|c| c.user_id.clone());
    sign_out_local(Some("Your account was deleted.".into()));
    offline::forget(&uid).await;
    storage::forget_user(&uid);
    crate::cache::forget_user(&uid).await;
    Ok(())
}

pub(super) async fn enter_ready() {
    enter(false).await
}

/// Into the app, once signed in with this device's keys; `first`: a new
/// account, whose first vault is made before anything shows it — before
/// the desktop app's setup, which may bring notes into it.
async fn enter(first: bool) {
    let ui = ui();
    let device_id = step(|c| c.device_id.clone());
    if let Some(d) = device_id
        && api::put::<_, ()>("/me/session/device", &BindDeviceRequest { device_id: d })
            .await
            .is_ok()
    {
        // The session is this device's now: the desktop app's Markdown
        // folder goes on with it.
        let expires = step(|c| c.me.as_ref().map(|m| m.session.expires_at));
        if let (Some(t), Some(e)) = (storage::token(), expires) {
            crate::desktop::session_changed(&t, e);
        }
    }
    load_prefs().await;
    // Post-quantum keys (#77, #78), once the server takes them: in the
    // background, nothing waits for it.
    leptos::task::spawn_local(super::pq::upgrade());
    refresh_vaults().await;
    refresh_shares().await;
    connect_socket();
    if first {
        first_vault().await;
    }
    // The desktop app: an account's setup first, once.
    if crate::desktop::needs_setup() {
        ui.phase.set(Phase::DesktopSetup { again: false });
    } else {
        ui.phase.set(Phase::Ready);
        go_to_last_location();
    }
    // The desktop app's list of accounts shows whose this one is.
    if let Some(u) = ui.user.get_untracked() {
        crate::desktop::account_seen(&u.display_name);
    }
    refresh_pending_devices().await;
    offline::ensure_worker().await;
}

/// The desktop app's initial setup is done (or skipped): not shown again
/// by itself, and the notes open.
pub async fn finish_desktop_setup() {
    if let Err(e) = crate::desktop::setup_done().await {
        util::warn(&format!("setup_done: {e}"));
    }
    let _ = crate::desktop::refresh().await;
    let ui = ui();
    if matches!(ui.phase.get_untracked(), Phase::DesktopSetup { .. }) {
        ui.phase.set(Phase::Ready);
        go_to_last_location();
    }
}

/// On the home page after a start: go back to where this person last was.
pub(super) fn go_to_last_location() {
    let ui = ui();
    if !matches!(ui.route.get_untracked(), Route::Home) {
        return;
    }
    let uid = step(|c| c.user_id.clone());
    if let Some(last) = storage::last_location(&uid) {
        let r = Route::parse(&last, "");
        let known = step(|c| match &r {
            Route::Shared(v, n) => c.shares.contains_key(&(v.clone(), n.clone())),
            _ => r
                .vault()
                .is_some_and(|v| c.replicas.get(v).is_some_and(|x| x.member)),
        });
        if known {
            navigate_replace(r);
        }
    }
}

// ------------------------------------------------------------------ devices

pub async fn refresh_pending_devices() {
    if let Ok(devs) = api::get::<Vec<DeviceInfo>>("/devices").await {
        ui().pending_devices.set(
            devs.into_iter()
                .filter(|d| d.status == DeviceStatus::Pending)
                .collect(),
        );
    }
}
