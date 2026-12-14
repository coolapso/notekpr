//! `agent …` and `gateway`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::sync::watch;

use crate::account::{self, AgentSetupOptions};
use crate::audit::AuditLog;
use crate::cli::*;
use crate::gateway::{self, Gateway};
use crate::hub::{Hub, HubOptions};
use crate::manage;
use crate::profile::ProfileStore;
use crate::session::Session;
use crate::{livesync, ui};

use super::sync::shutdown_signal;
use super::{Ctx, confirm_or_flag, serve_control};

// ---------------------------------------------------------------- agents

fn write_secret_file(path: &Path, secret: &str) -> Result<()> {
    if path.exists() {
        bail!(
            "{} already exists; choose another --secret-out",
            path.display()
        );
    }
    crate::fsutil::create_private_file(path, format!("{secret}\n").as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

async fn resolve_agent(s: &Session, reference: &str) -> Result<notekpr_core::protocol::AgentInfo> {
    let list = manage::agents(s).await?;
    let mut found: Vec<_> = list
        .into_iter()
        .filter(|a| a.id == reference || a.display_name.eq_ignore_ascii_case(reference))
        .collect();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!("no agent '{reference}' (see `notekpr agent list`)"),
        _ => bail!("several agents are named '{reference}'; use the id"),
    }
}

pub(super) async fn agent(ctx: &Ctx, c: AgentCmd) -> Result<()> {
    match c {
        AgentCmd::Setup {
            server,
            client_id,
            client_secret_file,
            insecure_http,
        } => {
            let out = account::agent_setup(
                &ctx.dirs,
                &ctx.profile,
                AgentSetupOptions {
                    server,
                    insecure_http,
                    client_id,
                    client_secret_file,
                },
            )
            .await?;
            crate::out!(
                "Agent '{}' is set up in profile '{}'{}.",
                out.display_name,
                ctx.profile,
                if out.created_keys {
                    " (new key pair created)"
                } else {
                    ""
                }
            );
            crate::out!("Agent key fingerprint: {}", out.fingerprint);
            crate::out!(
                "Ask the owner to check this fingerprint before sharing a vault with the agent\n\
                 (`notekpr vault share <vault> \"{}\"` shows the same value).",
                out.display_name
            );
            Ok(())
        }
        AgentCmd::Create { name, secret_out } => {
            let s = ctx.session()?;
            let created = manage::create_agent(&s, &name).await?;
            write_secret_file(&secret_out, &created.credential.client_secret)?;
            crate::out!(
                "created agent '{}' [{}]",
                created.agent.display_name,
                created.agent.id
            );
            crate::out!("client id:     {}", created.credential.client_id);
            crate::out!(
                "client secret: written to {} (mode 0600)",
                secret_out.display()
            );
            crate::out!(
                "On the agent's machine run:\n  notekpr --profile <name> agent setup --server {} --client-id {} \
                 --client-secret-file <file>",
                s.profile.server,
                created.credential.client_id
            );
            Ok(())
        }
        AgentCmd::List => {
            let s = ctx.session()?;
            let list = manage::agents(&s).await?;
            if ctx.json {
                ctx.print_json(&list);
                return Ok(());
            }
            for a in list {
                let fp = match &a.account_key {
                    Some(k) => k
                        .verify()
                        .map(|p| p.fingerprint())
                        .unwrap_or_else(|_| "INVALID KEY".into()),
                    None => "not set up yet".into(),
                };
                let creds: Vec<&str> = a
                    .credentials
                    .iter()
                    .filter(|c| c.revoked_at.is_none())
                    .map(|c| c.client_id.as_str())
                    .collect();
                crate::out!(
                    "{:<24} {fp}  credentials: {}  [{}]",
                    a.display_name,
                    creds.join(", "),
                    a.id
                );
            }
            Ok(())
        }
        AgentCmd::Fingerprint { agent } => {
            let s = ctx.session()?;
            let a = resolve_agent(&s, &agent).await?;
            match manage::agent_fingerprint(&s, &a.id).await? {
                Some(fp) => crate::out!("{fp}"),
                None => crate::out!("'{}' has not run `agent setup` yet", a.display_name),
            }
            Ok(())
        }
        AgentCmd::RotateSecret {
            agent,
            secret_out,
            keep_old,
            yes,
        } => {
            let s = ctx.session()?;
            let a = resolve_agent(&s, &agent).await?;
            if secret_out.exists() {
                bail!(
                    "{} already exists; choose another --secret-out",
                    secret_out.display()
                );
            }
            if !keep_old {
                confirm_or_flag(
                    yes,
                    &format!(
                        "Revoke the current credentials of '{}'? It stops working until `agent setup` runs again \
                         with the new secret (use --keep-old to revoke later).",
                        a.display_name
                    ),
                )?;
            }
            let c = manage::rotate_agent_secret(&s, &a.id, !keep_old, |c| {
                write_secret_file(&secret_out, &c.client_secret)
            })
            .await?;
            crate::out!(
                "new client id: {}\nclient secret written to {}",
                c.client_id,
                secret_out.display()
            );
            if !keep_old {
                crate::out!(
                    "old credentials revoked; re-run `agent setup` on the agent's machine with the new id and file"
                );
            }
            Ok(())
        }
        AgentCmd::Delete { agent, yes } => {
            let s = ctx.session()?;
            let a = resolve_agent(&s, &agent).await?;
            confirm_or_flag(
                yes,
                &format!("Delete agent '{}' and all its access?", a.display_name),
            )?;
            manage::delete_agent(&s, &a.id).await?;
            crate::out!(
                "deleted '{}'. The keys of the vaults and notes it could read are renewed the next time you sync them (`notekpr sync`).",
                a.display_name
            );
            Ok(())
        }
    }
}

// ---------------------------------------------------------------- gateway

fn gateway_token(store: &ProfileStore, rotate: bool) -> Result<(String, bool)> {
    store.update(|p| match (&p.gateway.token, rotate) {
        (Some(t), false) => (t.clone(), false),
        _ => {
            let t = gateway::new_token();
            p.gateway.token = Some(t.clone());
            (t, true)
        }
    })
}

pub(super) async fn gateway_cmd(ctx: &Ctx, a: GatewayArgs) -> Result<()> {
    let store = ctx.store()?;
    if let Some(GatewayCmd::Token { rotate }) = a.cmd {
        let (t, new) = gateway_token(&store, rotate)?;
        if new && rotate {
            ui::status("new gateway token (restart a running gateway to apply it):");
        }
        crate::out!("{t}");
        return Ok(());
    }
    if !a.listen.ip().is_loopback() && !a.allow_non_loopback {
        bail!(
            "refusing to serve decrypted notes on {} (not a loopback address). Use --allow-non-loopback only behind \
             a TLS proxy you control",
            a.listen
        );
    }
    let (token, created) = gateway_token(&store, false)?;
    if created {
        ui::status("created a gateway token; show it with `notekpr gateway token`");
    }
    let session = ctx.session()?;
    let audit = Arc::new(AuditLog::open(&session.data_dir()));
    let hub = Hub::start(
        session,
        HubOptions {
            vaults: a.vaults.clone(),
            read_only: a.read_only,
            offline_ok: true,
            catch_up: true,
            detached: false,
            quick_notes: false,
            shared_device: false,
        },
    )
    .await?;
    let _control = serve_control(ctx, &hub, Some(audit.clone())).await;
    let (stop_tx, stop_rx) = watch::channel(false);
    // If live sync ends on its own (session revoked), the gateway stops too
    // instead of silently serving data that is no longer kept up to date.
    let (ended_tx, mut ended_rx) = watch::channel(false);
    let live = tokio::spawn({
        let hub = hub.clone();
        async move {
            let r = livesync::run(hub, stop_rx).await;
            let _ = ended_tx.send(true);
            r
        }
    });
    let listener = tokio::net::TcpListener::bind(a.listen)
        .await
        .with_context(|| format!("binding {}", a.listen))?;
    ui::status(&format!(
        "gateway listening on http://{} — {} vault(s){}; audit log: {}",
        listener.local_addr()?,
        hub.vault_ids().len(),
        if a.read_only { ", read-only" } else { "" },
        audit.path().display()
    ));
    let gw = Arc::new(Gateway {
        hub: hub.clone(),
        token,
        audit,
    });
    let stopped = async move {
        tokio::select! {
            _ = shutdown_signal() => {}
            _ = ended_rx.changed() => {}
        }
    };
    gateway::serve(listener, gw, stopped).await?;
    let _ = stop_tx.send(true);
    let live_result = match tokio::time::timeout(Duration::from_secs(5), live).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(anyhow!("the sync task failed: {e}")),
        Err(_) => Ok(()),
    };
    if let Err(e) = &live_result {
        ui::warn(&format!(
            "the gateway stopped because live sync ended: {e:#}"
        ));
    }
    for id in hub.vault_ids() {
        let _ = tokio::time::timeout(Duration::from_secs(10), hub.push(&id)).await;
    }
    // The editing session ends with the process: keep a revision of what changed.
    hub.snapshot_idle(Duration::ZERO, livesync::SESSION_MIN_UPDATES)
        .await;
    hub.save_all().await;
    live_result
}
