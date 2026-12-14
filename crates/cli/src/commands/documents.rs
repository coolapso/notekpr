//! `ls`, `cat` and `write`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use notekpr_core::doc::{Entry, EntryKind};
use serde_json::json;

use crate::ops;
use crate::vault::ListKind;
use crate::{livesync, ui};

use super::{Ctx, op, report_pending};

// ---------------------------------------------------------------- documents

pub(super) async fn ls(
    ctx: &Ctx,
    vault: &str,
    folder: Option<&str>,
    recursive: bool,
) -> Result<()> {
    let hub = ctx.hub(&[vault]).await?;
    let v = hub.resolve(vault).await?;
    let g = v.lock().await;
    let list = g.list(folder.unwrap_or(""), recursive)?;
    if ctx.json {
        let j: Vec<_> = list
            .iter()
            .map(|l| match &l.entry {
                Some(e) if l.kind != ListKind::Folder => {
                    serde_json::to_value(ops::doc_info(&g, &l.path, e)).unwrap_or_default()
                }
                _ => json!({ "path": l.path, "kind": "folder" }),
            })
            .collect();
        ctx.print_json(&j);
        return Ok(());
    }
    // Names line up: when some entries have an icon, the others get as much
    // room.
    fn shown(e: &Entry) -> Option<&str> {
        ui::icon_text(e.icon.as_deref(), e.picture.is_some())
    }
    let icon_width = list
        .iter()
        .filter_map(|l| shown(l.entry.as_ref()?))
        .map(ui::display_width)
        .max();
    let icon = |e: Option<&Entry>| match (icon_width, e.and_then(shown)) {
        (None, _) => String::new(),
        (Some(w), Some(i)) => format!("{i}{} ", " ".repeat(w - ui::display_width(i))),
        (Some(w), None) => " ".repeat(w + 1),
    };
    for l in list {
        match (l.kind, &l.entry) {
            (ListKind::Folder, e) => {
                crate::out!("{:>10}  {:<20}  {}{}/", "", "", icon(e.as_ref()), l.path)
            }
            (_, Some(e)) => {
                let size = if e.kind == EntryKind::Note {
                    g.note_text(&e.id).len() as u64
                } else {
                    e.size.unwrap_or(0)
                };
                crate::out!(
                    "{:>10}  {:<20}  {}{}",
                    ui::fmt_size(size),
                    ui::fmt_time(e.modified),
                    icon(Some(e)),
                    l.path
                )
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) async fn cat(ctx: &Ctx, vault: &str, path: &str) -> Result<()> {
    let hub = ctx.hub(&[vault]).await?;
    let v = hub.resolve(vault).await?;
    let (_, e) = v
        .lock()
        .await
        .find(path)
        .ok_or_else(|| anyhow!("no document '{path}'"))?;
    let data = match e.kind {
        EntryKind::Note => {
            let doc = op(ops::read_document(&hub, vault, path).await)?;
            if ctx.json {
                ctx.print_json(&doc);
                return Ok(());
            }
            doc.content.into_bytes()
        }
        EntryKind::Attachment => hub.session.attachment(&v, &e.id).await?,
        // As a .drawing file, its pictures inside (with `--json`: its
        // details, file and words).
        EntryKind::Drawing if ctx.json => {
            ctx.print_json(&op(ops::read_document(&hub, vault, path).await)?);
            return Ok(());
        }
        EntryKind::Drawing => ops::drawing_file(&hub, &v, &e.id).await.into_bytes(),
        EntryKind::Folder => bail!("'{path}' is a folder; use `ls`"),
    };
    ui::out_bytes(&data);
    Ok(())
}

pub(super) async fn write(
    ctx: &Ctx,
    vault: &str,
    path: &str,
    attachment: bool,
    append: bool,
    if_match: Option<&str>,
) -> Result<()> {
    let data = ui::read_stdin().context("reading stdin")?;
    let hub = ctx.hub(&[vault]).await?;
    let out = if attachment {
        op(ops::put_attachment(&hub, vault, path, &data, None).await)?
    } else if notekpr_core::paths::is_drawing(path) && !append {
        // A drawing: its file (ours, Excalidraw's or Obsidian's) on stdin,
        // or a PNG or SVG with the drawing inside.
        op(ops::put_drawing(&hub, vault, path, &data).await)?
    } else {
        let text = String::from_utf8(data)
            .map_err(|_| anyhow!("stdin is not UTF-8 text; use --attachment for binary files"))?;
        if append {
            op(ops::append_document(&hub, vault, path, &text).await)?
        } else {
            op(ops::put_document(&hub, vault, path, &text, if_match).await)?
        }
    };
    hub.snapshot_idle(Duration::ZERO, livesync::SESSION_MIN_UPDATES)
        .await;
    let what = if out.created {
        "created"
    } else if out.changed {
        "updated"
    } else {
        "unchanged"
    };
    crate::out!("{what} {}", out.path);
    let quick_notes = hub.resolve(vault).await?.lock().await.is_quick_notes();
    report_pending(
        out.pending_changes,
        false,
        out.read_only,
        out.vault_full,
        out.held,
        quick_notes,
    );
    Ok(())
}

/// Words joined with spaces, else stdin (asking for it on a terminal).
pub(super) fn text_arg(words: &[String], what: &str) -> Result<String> {
    let text = if words.is_empty() {
        if ui::stdin_is_tty() {
            eprintln!("Type your {what}, then press Ctrl+D:");
        }
        String::from_utf8(ui::read_stdin().context("reading stdin")?)
            .map_err(|_| anyhow!("stdin is not UTF-8 text"))?
    } else {
        words.join(" ")
    };
    if text.trim().is_empty() {
        bail!("nothing to say: pass the text as an argument or on stdin");
    }
    Ok(text.trim_end().to_string())
}
