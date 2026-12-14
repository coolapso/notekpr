//! `login`, `status` and `devices`.

use anyhow::{Context, Result, bail};
use notekpr_core::protocol::{DeviceStatus, PrincipalKind};
use serde_json::json;

use crate::account::{self, LoginOptions};
use crate::cli::*;
use crate::hub::{Hub, HubOptions};
use crate::manage;
use crate::session::Session;
use crate::ui;

use super::vaults::storage_text;
use super::{Ctx, confirm_or_flag, show_recovery_key};

// ---------------------------------------------------------------- login & status

pub(super) async fn login(ctx: &Ctx, a: LoginArgs) -> Result<()> {
    sign_in(ctx, a).await?;
    // Nothing to sync yet (the quick notes are no vault): how to start. The
    // vault is theirs to name, so none is made here.
    if let Ok(s) = ctx.session()
        && let Ok(vaults) = s.api.vaults().await
        && vaults.iter().all(|v| v.kind.is_section())
    {
        let p = if ctx.profile == crate::profile::DEFAULT_PROFILE {
            String::new()
        } else {
            format!("--profile {} ", ctx.profile)
        };
        ui::status(&format!(
            "No vaults yet: create one, then sync it with a folder of Markdown files, or import notes into it:\n  \
             notekpr {p}vault create <name>\n  \
             notekpr {p}sync --dir <folder>               each vault a folder in it, synced both ways\n  \
             notekpr {p}import <name> <folder or .zip>\n\
             (or `notekpr {p}setup`, which asks)"
        ));
    }
    Ok(())
}

/// `login` without its hints: signs in, shows a new recovery key and says
/// who is signed in.
pub(crate) async fn sign_in(ctx: &Ctx, a: LoginArgs) -> Result<account::LoginOutcome> {
    let store = ctx.store()?;
    let server = match a
        .server
        .or_else(|| store.load().ok().flatten().map(|p| p.server))
    {
        Some(s) => s,
        None => bail!(
            "--server URL is required for the first login of profile '{}'",
            ctx.profile
        ),
    };
    let out = account::login(
        &ctx.dirs,
        &ctx.profile,
        LoginOptions {
            server,
            insecure_http: a.insecure_http,
            dev_user: a.dev_user,
            device_name: a.device_name,
            recovery_key: match &a.recovery_key_file {
                Some(f) => Some(
                    std::fs::read_to_string(f)
                        .with_context(|| format!("reading {}", f.display()))?
                        .trim()
                        .to_string(),
                ),
                None => std::env::var("NOTEKPR_RECOVERY_KEY")
                    .ok()
                    .filter(|k| !k.trim().is_empty()),
            },
            interactive: true,
            approval_timeout: None,
        },
    )
    .await?;
    if let Some(rk) = &out.recovery_key {
        show_recovery_key(rk);
        if let Err(e) = account::recovery_key_shown(&ctx.dirs, &ctx.profile) {
            tracing::warn!("could not clear the pending account setup: {e:#}");
        }
    }
    let how = if out.recovery_key.is_some() {
        "account keys created on this device"
    } else if out.reused_device {
        "session renewed"
    } else if out.recovered {
        "device unlocked with the recovery key"
    } else {
        "device approved"
    };
    crate::out!(
        "Signed in as {} (profile '{}'): {how}.",
        out.user.display_name,
        ctx.profile
    );
    crate::out!("Account key fingerprint: {}", out.fingerprint);
    Ok(out)
}

/// The server's link to where people manage their account elsewhere, if it
/// has one (and it is a plain web address).
async fn account_page(session: &Session) -> Option<notekpr_core::protocol::AccountPage> {
    let page = session.server_info().await.ok()?.account_page.clone()?;
    notekpr_core::protocol::account_page_host(&page.url)
        .is_some()
        .then_some(page)
}

pub(super) async fn status(ctx: &Ctx) -> Result<()> {
    let store = ctx.store()?;
    let p = store.require()?;
    if ctx.json {
        let mut out = json!({
            "profile": ctx.profile, "server": p.server, "kind": p.kind, "user_id": p.user_id,
            "display_name": p.display_name, "device_id": p.device_id, "device_pending": p.device_pending,
            "signed_in": p.session_token.is_some() || p.agent.is_some(),
            "mirror_dir": p.sync.mirror_dir,
        });
        if let Ok(s) = ctx.session() {
            let hub = Hub::start(
                s.clone(),
                HubOptions {
                    offline_ok: true,
                    detached: ctx.detached,
                    ..Default::default()
                },
            )
            .await?;
            out["online"] = json!(hub.is_online());
            out["fingerprint"] = json!(s.fingerprint());
            if p.kind == PrincipalKind::Human
                && let Some(a) = account_page(&s).await
            {
                out["account_page"] = json!(a);
            }
            out["vaults"] = serde_json::to_value(hub.summaries().await)?;
        }
        ctx.print_json(&out);
        return Ok(());
    }
    crate::out!("Profile:   {} ({})", ctx.profile, p.kind.as_str());
    crate::out!("Server:    {}", p.server);
    crate::out!(
        "User:      {} ({})",
        p.display_name.clone().unwrap_or_default(),
        p.user_id.clone().unwrap_or_default()
    );
    if p.device_pending {
        crate::out!("Device:    waiting for approval — run `notekpr login` again to continue");
        return Ok(());
    }
    let session = ctx.session()?;
    crate::out!("Key:       {}", session.fingerprint());
    match (&p.session_token, p.kind) {
        (None, PrincipalKind::Human) => {
            crate::out!("Session:   signed out (local copies only) — run `notekpr login`")
        }
        (_, PrincipalKind::Agent) => crate::out!(
            "Session:   agent client credentials ({})",
            p.agent.as_ref().map(|a| a.client_id.as_str()).unwrap_or("")
        ),
        (Some(_), _) => {
            if let Some(exp) = p.session_expires_at {
                crate::out!("Session:   valid until {}", ui::fmt_time(exp));
            }
        }
    }
    let hub = Hub::start(
        session.clone(),
        HubOptions {
            offline_ok: true,
            detached: ctx.detached,
            ..Default::default()
        },
    )
    .await?;
    match session.server_info().await {
        Ok(i) => crate::out!("Online:    yes ({} {})", i.name, i.version),
        Err(e) => crate::out!("Online:    no ({e})"),
    }
    // Where the server's administrators have people manage their account.
    if p.kind == PrincipalKind::Human
        && let Some(a) = account_page(&session).await
    {
        crate::out!("Account:   {} — {}", a.label, a.url);
    }
    if p.kind == PrincipalKind::Human
        && hub.is_online()
        && let Ok(devs) = manage::devices(&session).await
    {
        crate::out!("Devices:");
        for d in devs {
            let cur = if Some(&d.id) == p.device_id.as_ref() {
                " (this device)"
            } else {
                ""
            };
            crate::out!("  {:<10} {}{cur}  [{}]", d.status.as_str(), d.name, d.id);
        }
    }
    crate::out!("Vaults:");
    for s in hub.summaries().await {
        let ro = s
            .read_only
            .as_ref()
            .map(|r| format!(" READ-ONLY: {r}"))
            .unwrap_or_default();
        let last = s
            .last_sync
            .map(ui::fmt_time)
            .unwrap_or_else(|| "never".into());
        let big = if s.too_large_changes > 0 {
            format!(" {} TOO LARGE to upload (kept here)", s.too_large_changes)
        } else {
            String::new()
        };
        crate::out!(
            "  {:<24} {:<7} {:>4} docs  {:>3} pending{big}  {}  synced {last}{}{ro}  [{}]",
            s.name,
            s.role.as_str(),
            s.documents,
            s.pending_changes,
            storage_text(&s),
            if s.archived { " (archived)" } else { "" },
            s.id
        );
    }
    for id in hub.waiting_for_keys() {
        crate::out!("  (shared with you, waiting for its key)  [{id}]");
    }
    match &p.sync.mirror_dir {
        Some(d) => crate::out!("Mirror:    {} (plaintext files)", d.display()),
        None => crate::out!("Mirror:    off (encrypted local copies only)"),
    }
    Ok(())
}

// ---------------------------------------------------------------- devices

pub(super) async fn devices(ctx: &Ctx, c: DevicesCmd) -> Result<()> {
    let s = ctx.session()?;
    if s.kind == PrincipalKind::Agent {
        bail!("agents have no devices");
    }
    match c {
        DevicesCmd::List => {
            let list = manage::devices(&s).await?;
            if ctx.json {
                ctx.print_json(&list);
                return Ok(());
            }
            // Devices without post-quantum keys yet (#77): until they open
            // again (or are removed), the account secret is also sealed to
            // them with X25519 alone.
            let pq = s.pq().await.unwrap_or(false);
            let not_upgraded = |d: &notekpr_core::protocol::DeviceInfo| {
                pq && d.status == DeviceStatus::Active && d.kem_public.is_none()
            };
            for d in &list {
                let cur = if Some(&d.id) == s.profile.device_id.as_ref() {
                    "  <- this device"
                } else {
                    ""
                };
                let old = if not_upgraded(d) {
                    "  (not upgraded)"
                } else {
                    ""
                };
                crate::out!(
                    "{:<10} {:<36} {:<30} added {}{cur}{old}",
                    d.status.as_str(),
                    d.id,
                    d.name,
                    ui::fmt_time(d.created_at)
                );
            }
            if list.iter().any(not_upgraded) {
                crate::out!(
                    "\nDevices marked \"not upgraded\" haven't opened notekpr since it moved to post-quantum \
                     keys: until they do (or you remove them), your keys are also sealed to them the old way."
                );
            }
            let pending: Vec<_> = list
                .iter()
                .filter(|d| d.status == DeviceStatus::Pending)
                .collect();
            if !pending.is_empty() {
                crate::out!(
                    "\n{} device(s) waiting: `notekpr devices approve <id>`",
                    pending.len()
                );
            }
            Ok(())
        }
        DevicesCmd::Approve { id, yes } => {
            let (d, code) = manage::pending_device(&s, &id).await?;
            crate::out!("Device:            {}", d.name);
            crate::out!("Verification code: {code}");
            confirm_or_flag(yes, "Does the new device show exactly this code?")?;
            manage::approve_device(&s, &d).await?;
            crate::out!("Approved '{}'.", d.name);
            Ok(())
        }
        DevicesCmd::Revoke { id, yes } => {
            if Some(&id) == s.profile.device_id.as_ref() {
                ui::warn("this is the device you are using; it will be signed out");
            }
            confirm_or_flag(yes, &format!("Remove device {id} from your account?"))?;
            manage::revoke_device(&s, &id).await?;
            crate::out!(
                "Device removed. If it may be compromised, rotate the keys of your shared vaults (`vault rotate`)."
            );
            Ok(())
        }
    }
}
