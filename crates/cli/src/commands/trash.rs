//! `trash …` and `history`.

use anyhow::{Result, bail};
use notekpr_core::doc::Entry;
use serde::Serialize;

use crate::cli::*;
use crate::ops;
use crate::ui;

use super::{Ctx, confirm_or_flag, op, report_push};

pub(super) async fn trash(ctx: &Ctx, c: TrashCmd) -> Result<()> {
    match c {
        TrashCmd::List { vault } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let list = v.lock().await.trashed();
            // Deleted for good, still kept by the server (owner and admins).
            let gone = match ops::deleted_for_good(&hub, &vault).await {
                Ok(g) => g,
                Err(e) => {
                    ui::warn(&format!("could not list what was deleted for good: {e}"));
                    vec![]
                }
            };
            if ctx.json {
                #[derive(Serialize)]
                struct Item {
                    #[serde(flatten)]
                    entry: Entry,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    kept_until: Option<i64>,
                }
                let items: Vec<Item> = list
                    .into_iter()
                    .map(|entry| Item {
                        entry,
                        kept_until: None,
                    })
                    .chain(gone.into_iter().map(|(entry, until)| Item {
                        entry,
                        kept_until: Some(until),
                    }))
                    .collect();
                ctx.print_json(&items);
                return Ok(());
            }
            if list.is_empty() {
                crate::out!("the trash is empty");
            }
            for e in list {
                crate::out!(
                    "{}  {:<10}  {}  [{}]",
                    ui::fmt_time(e.trashed.unwrap_or(0)),
                    e.kind.as_str(),
                    e.path,
                    e.id
                );
            }
            if !gone.is_empty() {
                crate::out!(
                    "deleted for good, can be undone (`notekpr trash undo <vault> <entry>`):"
                );
                for (e, until) in gone {
                    crate::out!(
                        "{}  {:<10}  {}  [{}]  kept until {}",
                        ui::fmt_time(e.purged.unwrap_or(0)),
                        e.kind.as_str(),
                        e.path,
                        e.id,
                        ui::fmt_time(until)
                    );
                }
            }
            Ok(())
        }
        TrashCmd::Undo { vault, entry } => {
            let hub = ctx.hub(&[&vault]).await?;
            let e = op(ops::undo_purge(&hub, &vault, &entry).await)?;
            crate::out!(
                "{} is back in the trash (`notekpr trash restore` takes it out)",
                e.path
            );
            Ok(())
        }
        TrashCmd::Restore { vault, entry } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let (vid, e) = {
                let mut g = v.lock().await;
                let e = g.restore(&entry)?;
                g.save()?;
                (g.id().to_string(), e)
            };
            report_push(hub.local_changed(&vid, vec![], true).await);
            crate::out!("restored {}", e.path);
            Ok(())
        }
        TrashCmd::Empty { vault, yes } => {
            let hub = ctx.hub(&[&vault]).await?;
            confirm_or_flag(yes, "Delete everything in the trash for good?")?;
            let n = op(ops::empty_trash(&hub, &vault).await)?;
            crate::out!("deleted {n} item(s) for good");
            Ok(())
        }
    }
}

pub(super) async fn history(ctx: &Ctx, h: HistoryArgs) -> Result<()> {
    match h.cmd {
        Some(HistoryCmd::Show {
            vault,
            path,
            revision,
        }) => {
            let hub = ctx.hub(&[&vault]).await?;
            let text = op(ops::revision(&hub, &vault, &path, &revision).await)?;
            ui::out_text(&text);
            Ok(())
        }
        Some(HistoryCmd::Restore {
            vault,
            path,
            revision,
        }) => {
            let hub = ctx.hub(&[&vault]).await?;
            let text = op(ops::revision(&hub, &vault, &path, &revision).await)?;
            let out = op(ops::put_document(&hub, &vault, &path, &text, None).await)?;
            crate::out!("{} restored to revision {revision}", out.path);
            Ok(())
        }
        None => {
            let (Some(vault), Some(path)) = (h.vault, h.path) else {
                bail!(
                    "usage: notekpr history <vault> <path>  |  history show <vault> <path> <revision>"
                );
            };
            let hub = ctx.hub(&[&vault]).await?;
            let revs = op(ops::history(&hub, &vault, &path).await)?;
            if ctx.json {
                ctx.print_json(&revs);
                return Ok(());
            }
            if revs.is_empty() {
                crate::out!(
                    "no stored revisions yet (they are created as a document accumulates edits)"
                );
            }
            for r in revs {
                crate::out!(
                    "{}  {:>10}  {}",
                    ui::fmt_time(r.created_at),
                    ui::fmt_size(r.size as u64),
                    r.id
                );
            }
            Ok(())
        }
    }
}
