//! `quick` and `shapes`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::cli::*;
use crate::ops;
use crate::{fsutil, livesync, ui};

use super::{Ctx, op, report_pending};

/// `quick`: add a quick note, list them, delete one for good or move one to
/// a vault. Only the quick notes are opened (and the vault moved to).
pub(super) async fn quick(ctx: &Ctx, a: QuickArgs) -> Result<()> {
    if a.list {
        let hub = ctx.hub_with_quick_notes(&[]).await?;
        let q = op(ops::list_quick_notes(&hub, a.limit).await)?;
        if ctx.json {
            ctx.print_json(&q);
        } else if q.count == 0 {
            crate::out!("no quick notes yet — add one with `notekpr quick <text>`");
        } else {
            crate::out!("{}", quick_count(q.count, q.limit));
            for n in &q.notes {
                crate::out!(
                    "{:<18}  {}{}",
                    n.title,
                    n.preview,
                    if n.waiting_for_room {
                        "  (on this device until there's room)"
                    } else {
                        ""
                    }
                );
            }
            if q.notes.len() < q.count {
                crate::out!("… and {} older (--limit)", q.count - q.notes.len());
            }
        }
        return Ok(());
    }
    if let Some(note) = &a.delete {
        let hub = ctx.hub_with_quick_notes(&[]).await?;
        let path = op(ops::delete_quick_note(&hub, note).await)?;
        crate::out!("deleted '{}' for good", notekpr_core::paths::title(&path));
        return Ok(());
    }
    if let Some(note) = &a.move_note {
        let to = a.to.clone().unwrap_or_default();
        let hub = ctx.hub_with_quick_notes(&[&to]).await?;
        let m = op(ops::move_to_vault(
            &hub,
            None,
            note,
            &to,
            a.folder.as_deref().unwrap_or(""),
            a.name.as_deref(),
        )
        .await)?;
        if ctx.json {
            ctx.print_json(&m);
            return Ok(());
        }
        let name = hub.resolve(&m.vault).await?.lock().await.name().to_string();
        crate::out!("moved to '{name}': {}", m.path);
        if !m.removed {
            ui::warn(&format!(
                "the copy in '{name}' isn't on the server yet, so the quick note is kept; delete it with \
                 `notekpr quick --delete \"{}\"` once it is",
                notekpr_core::paths::title(&m.from_path)
            ));
        }
        return Ok(());
    }
    let text = if a.text.is_empty() {
        if ui::stdin_is_tty() {
            eprintln!("Type your quick note, then press Ctrl+D:");
        }
        String::from_utf8(ui::read_stdin().context("reading stdin")?)
            .map_err(|_| anyhow!("stdin is not UTF-8 text"))?
    } else {
        a.text.join(" ")
    };
    if text.trim().is_empty() {
        bail!("nothing to save: pass the text as an argument or on stdin");
    }
    let hub = ctx.hub_with_quick_notes(&[]).await?;
    let out = op(ops::create_quick_note(&hub, &text).await)?;
    hub.snapshot_idle(Duration::ZERO, livesync::SESSION_MIN_UPDATES)
        .await;
    if ctx.json {
        ctx.print_json(&out);
    } else {
        let q = op(ops::list_quick_notes(&hub, 0).await)?;
        crate::out!(
            "added {} ({})",
            notekpr_core::paths::title(&out.path),
            quick_count(q.count, q.limit)
        );
    }
    report_pending(
        out.pending_changes,
        false,
        out.read_only,
        out.vault_full,
        out.held,
        true,
    );
    Ok(())
}

pub(super) async fn shapes(ctx: &Ctx, c: ShapesCmd) -> Result<()> {
    // They are kept in the Personal storage, with the quick notes.
    let hub = ctx.hub_with_quick_notes(&[]).await?;
    match c {
        ShapesCmd::Ls => {
            let items = ops::list_library(&hub).await;
            if ctx.json {
                ctx.print_json(&items);
            } else if items.is_empty() {
                crate::out!(
                    "no saved shapes yet — save some in a drawing, or with `notekpr shapes import <file.excalidrawlib>`"
                );
            } else {
                for i in &items {
                    let mut kinds: Vec<(&str, usize)> = Vec::new();
                    for k in &i.elements {
                        match kinds.iter_mut().find(|(n, _)| n == k) {
                            Some((_, c)) => *c += 1,
                            None => kinds.push((k, 1)),
                        }
                    }
                    let kinds: Vec<String> = kinds
                        .into_iter()
                        .map(|(k, c)| {
                            if c == 1 {
                                k.to_string()
                            } else {
                                format!("{c} × {k}")
                            }
                        })
                        .collect();
                    crate::out!(
                        "{:<8}  {:<20}  {:<24}  {}",
                        i.id.chars().take(8).collect::<String>(),
                        ui::fmt_time(i.created),
                        i.name.as_deref().unwrap_or("(no name)"),
                        kinds.join(", ")
                    );
                }
            }
        }
        ShapesCmd::Import { file } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let r = op(ops::import_library(&hub, &text).await)?;
            if ctx.json {
                ctx.print_json(&r);
            } else {
                let mut said = vec![format!("saved {} shape(s)", r.added)];
                if r.already > 0 {
                    said.push(format!("{} saved already", r.already));
                }
                crate::out!("{}", said.join("; "));
                if r.too_large > 0 {
                    ui::warn(&format!(
                        "{} shape(s) were left out: too large for this server",
                        r.too_large
                    ));
                }
            }
            report_pending(
                r.pending_changes,
                false,
                r.read_only,
                r.vault_full,
                r.held,
                true,
            );
        }
        ShapesCmd::Rename { id, name } => {
            let r = op(ops::rename_library_item(&hub, &id, &name).await)?;
            if ctx.json {
                ctx.print_json(&r);
            } else if name.trim().is_empty() {
                crate::out!("the shape has no name now");
            } else {
                crate::out!("renamed the shape");
            }
            report_pending(
                r.pending_changes,
                false,
                r.read_only,
                r.vault_full,
                r.held,
                true,
            );
        }
        ShapesCmd::Rm { ids } => {
            let r = op(ops::remove_library_items(&hub, &ids).await)?;
            if ctx.json {
                ctx.print_json(&r);
            } else {
                crate::out!("removed {} shape(s)", r.ids.len());
            }
            report_pending(
                r.pending_changes,
                false,
                r.read_only,
                r.vault_full,
                r.held,
                true,
            );
        }
        ShapesCmd::Export { ids, out, force } => {
            let items = op(ops::find_library(&hub, &ids).await)?;
            let file = notekpr_draw::file::write_library(&items);
            match out {
                None => crate::out!("{file}"),
                Some(out) => {
                    if out.exists() && !force {
                        bail!("{} exists (use --force to replace it)", out.display());
                    }
                    fsutil::write_atomic(&out, file.as_bytes(), true)
                        .with_context(|| format!("writing {}", out.display()))?;
                    crate::out!("wrote {} shape(s) to {}", items.len(), out.display());
                }
            }
        }
    }
    Ok(())
}

/// "3 of 20 quick notes".
pub(super) fn quick_count(count: usize, limit: Option<notekpr_core::protocol::Limit>) -> String {
    match limit.and_then(|l| l.max()) {
        Some(max) => format!("{count} of {max} quick notes"),
        None if count == 1 => "1 quick note".to_string(),
        None => format!("{count} quick notes"),
    }
}
