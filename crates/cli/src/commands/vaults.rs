//! `vault …`.

use anyhow::{Result, bail};
use notekpr_core::engine::PinStatus;
use notekpr_core::protocol::{Limit, MIB, PrincipalKind, Role};
use serde_json::json;

use crate::cli::*;
use crate::manage;
use crate::ui;

use super::quick::quick_count;
use super::{Ctx, confirm_or_flag, mirror_folders_to_remove, remove_mirror_folders};

// ---------------------------------------------------------------- vaults

/// What a vault takes on the server, of how much it may (`FULL`: its
/// changes wait here until it has room; the administrator who can give it
/// more finds it by its id).
pub(super) fn storage_text(s: &crate::hub::VaultSummary) -> String {
    let used = ui::fmt_size(s.storage_bytes);
    let of = match s.storage_limit_mb.max() {
        Some(mb) => format!("{used} of {}", ui::fmt_size(mb.saturating_mul(MIB))),
        None => used,
    };
    if s.full { format!("{of} FULL") } else { of }
}

pub(super) async fn vault(ctx: &Ctx, c: VaultCmd) -> Result<()> {
    match c {
        VaultCmd::List => {
            let hub = ctx.hub(&[]).await?;
            let list = hub.summaries().await;
            if ctx.json {
                ctx.print_json(&list);
                return Ok(());
            }
            // The quick notes are no vault: a line of their own.
            let (sections, list): (Vec<_>, Vec<_>) =
                list.into_iter().partition(|s| s.kind.is_section());
            if list.is_empty() {
                crate::out!("no vaults yet — create one with `notekpr vault create <name>`");
            }
            for s in list {
                let name = match ui::icon_text(s.icon.as_deref(), s.picture) {
                    Some(i) => format!("{i} {}", s.name),
                    None => s.name.clone(),
                };
                // Drawings, when there are some or a limit to them.
                let drawings = if s.drawings > 0 || s.drawing_limit != Limit::Unlimited {
                    format!(
                        ", {}",
                        notekpr_core::drawings::count_text(s.drawings, s.drawing_limit)
                    )
                } else {
                    String::new()
                };
                crate::out!(
                    "{:<28} {:<7} {:>4} docs{drawings}  {}{}{}  [{}]",
                    name,
                    s.role.as_str(),
                    s.documents,
                    storage_text(&s),
                    if s.archived { "  (archived)" } else { "" },
                    s.read_only
                        .map(|r| format!("  READ-ONLY: {r}"))
                        .unwrap_or_default(),
                    s.id
                );
            }
            for id in hub.waiting_for_keys() {
                crate::out!("{:<28} (waiting for its key from the owner)  [{id}]", "?");
            }
            for s in sections {
                crate::out!(
                    "\n{}, {} (`notekpr quick --list`)",
                    quick_count(s.documents, s.note_limit),
                    storage_text(&s)
                );
            }
            Ok(())
        }
        VaultCmd::Create { name } => {
            let s = ctx.session()?;
            let v = manage::create_vault(&s, &name).await?;
            crate::out!("created vault '{}' [{}]", v.name(), v.id());
            Ok(())
        }
        VaultCmd::Rename { vault, name } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            manage::rename_vault(&hub.session, &v, &name).await?;
            crate::out!("renamed to '{name}'");
            Ok(())
        }
        VaultCmd::Icon {
            vault,
            icon,
            remove,
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let icon = if remove { None } else { icon };
            manage::set_vault_icon(&hub.session, &v, icon.as_deref()).await?;
            match icon {
                Some(i) => crate::out!("{i} {vault}"),
                None => crate::out!("removed the icon of {vault}"),
            }
            Ok(())
        }
        VaultCmd::Archive { vault, undo } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            manage::set_archived(&hub.session, &v, !undo).await?;
            crate::out!("{}", if undo { "unarchived" } else { "archived" });
            Ok(())
        }
        VaultCmd::ViewersComment { vault, setting } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let on = setting == "on";
            manage::set_viewers_comment(&hub.session, &v, on).await?;
            crate::out!(
                "viewers {} comment",
                if on { "can" } else { "can no longer" }
            );
            Ok(())
        }
        VaultCmd::Delete { vault, yes } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let name = v.lock().await.name().to_string();
            if !yes {
                if !ui::stdin_is_tty() {
                    bail!("pass --yes to delete without a prompt");
                }
                let typed = ui::prompt_line(&format!(
                    "This permanently deletes '{name}' and all its documents for every member.\nType the vault name to confirm: "
                ))?;
                if typed != name {
                    bail!("cancelled");
                }
            }
            manage::delete_vault(&hub.session, &v).await?;
            crate::out!("deleted '{name}'");
            Ok(())
        }
        VaultCmd::Members { vault } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            manage::grant_pending(&hub).await;
            let list = manage::members(&hub.session, &v).await?;
            if ctx.json {
                let j: Vec<_> = list
                    .iter()
                    .map(|m| {
                        json!({
                            "user_id": m.member.user.id, "name": m.member.user.display_name, "kind": m.member.user.kind,
                            "role": m.member.role, "has_key": m.member.has_current_key,
                            "fingerprint": m.key.as_ref().map(|k| k.fingerprint.clone()),
                            "pin": m.key.as_ref().map(|k| manage::pin_label(k.pin)),
                            "vouched_by_owner": m.signed.then_some(m.vouched),
                        })
                    })
                    .collect();
                ctx.print_json(&j);
                return Ok(());
            }
            // A vault others use with us as its only owner depends on our
            // account alone.
            let me = &hub.session.user_id;
            let owners = list.iter().filter(|m| m.member.role == Role::Owner).count();
            let alone = owners == 1
                && list
                    .iter()
                    .any(|m| m.member.user.id == *me && m.member.role == Role::Owner)
                && list
                    .iter()
                    .any(|m| m.member.user.id != *me && m.member.user.kind == PrincipalKind::Human);
            for m in list {
                let fp = match (&m.key, &m.key_error) {
                    (Some(k), _) => format!("{}  ({})", k.fingerprint, manage::pin_label(k.pin)),
                    (None, Some(e)) => format!("KEY INVALID: {e}"),
                    (None, None) => "no keys yet".into(),
                };
                let key = if !m.vouched {
                    "  [NOT ADDED BY THE OWNER — the server lists them, the signed membership log doesn't]"
                } else if m.member.has_current_key {
                    ""
                } else {
                    "  [waiting for vault key]"
                };
                crate::out!(
                    "{:<24} {:<6} {:<7} {fp}{key}",
                    m.member.user.display_name,
                    m.member.user.kind.as_str(),
                    m.member.role.as_str()
                );
            }
            if alone {
                ui::status(&format!(
                    "you're the only owner of '{vault}', and others use it: if you lost your account, nobody could \
                     manage its people or keys any more. Make someone you trust an owner too: notekpr vault share \
                     '{vault}' <person> --role owner"
                ));
            }
            Ok(())
        }
        VaultCmd::Share {
            vault,
            user,
            role,
            accept_new_key,
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let role = match role {
                MemberRole::Owner => Role::Owner,
                MemberRole::Admin => Role::Admin,
                MemberRole::Editor => Role::Editor,
                MemberRole::Viewer => Role::Viewer,
            };
            let out = match manage::share_or_invite(
                &hub.session,
                &v,
                &user,
                role.clone(),
                accept_new_key,
            )
            .await?
            {
                manage::Shared::Done(out) => out,
                manage::Shared::Invited(who) => {
                    crate::out!(
                        "invited {who} as {}: they get access once they accept (`notekpr invitations list`)",
                        role.as_str()
                    );
                    return Ok(());
                }
            };
            let who = format!("{} ({})", out.user.display_name, out.user.kind.as_str());
            if out.updated_role {
                crate::out!("{who} is now {}", role.as_str());
            } else {
                crate::out!("shared with {who} as {}", role.as_str());
            }
            match (&out.fingerprint, out.pin) {
                (Some(fp), Some(PinStatus::New)) => crate::out!(
                    "Their key fingerprint: {fp}\nCompare it with them (or with `agent setup` output for an agent) over a \
                     trusted channel. It is now pinned; you will be warned if it ever changes."
                ),
                (Some(fp), _) => {
                    crate::out!("Their key fingerprint: {fp} (matches the pinned one)")
                }
                (None, _) => crate::out!(
                    "{} has not set up encryption yet; the vault key is shared automatically by your client \
                     (run `notekpr sync` or `vault members`) once they have.",
                    out.user.display_name
                ),
            }
            if !out.key_shared && out.fingerprint.is_some() {
                ui::warn("the vault key was not shared");
            }
            Ok(())
        }
        VaultCmd::Unshare { vault, user } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let (u, epoch) = manage::unshare(&hub.session, &v, &user).await?;
            crate::out!(
                "removed {} and rotated the vault key (epoch {epoch}). They keep whatever they already downloaded, \
                 but cannot read anything written from now on.",
                u.display_name
            );
            Ok(())
        }
        VaultCmd::Rotate { vault } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let epoch = hub.session.rotate_keys(&v).await?;
            crate::out!("vault key rotated (epoch {epoch})");
            Ok(())
        }
        VaultCmd::Leave {
            vault,
            yes,
            remove_mirror,
        } => {
            // Opening the hub catches up and uploads queued changes first.
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let (name, vid, unsynced) = {
                let g = v.lock().await;
                (
                    g.name().to_string(),
                    g.id().to_string(),
                    g.replica.pending.len() + g.outbox.held_count() + g.pending_blobs.len(),
                )
            };
            let mut prompt = format!("Leave '{name}' and delete its local copy?");
            if unsynced > 0 {
                ui::warn(&format!(
                    "{unsynced} change(s) to '{name}' could not be uploaded and will be LOST"
                ));
                prompt =
                    format!("{unsynced} change(s) were never uploaded and will be lost. {prompt}");
            }
            confirm_or_flag(yes, &prompt)?;
            let ids = [vid].into_iter().collect();
            let mirror = mirror_folders_to_remove(ctx, &ids, yes, remove_mirror)?;
            manage::leave_vault(&hub.session, &v).await?;
            if let Some(folders) = mirror {
                remove_mirror_folders(&folders);
            }
            crate::out!("left '{name}'");
            Ok(())
        }
    }
}
