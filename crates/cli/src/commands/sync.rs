//! `sync`: the daemon, and `sync --once`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::sync::watch;

use crate::cli::*;
use crate::hub::{Hub, HubOptions};
use crate::mirror::{Mirror, MirrorOptions};
use crate::{livesync, ui};

use super::{Ctx, serve_control};

// ---------------------------------------------------------------- sync daemon

pub(crate) fn plaintext_note(dir: &Path) -> String {
    format!(
        "Plaintext mirror: decrypted Markdown files are written to {}.\n\
         They are protected only by file permissions and your disk encryption — anyone (or any program)\n\
         that can read this directory can read these notes, and backup/cloud-sync tools may copy them.\n\
         The encrypted copies and everything on the server stay end-to-end encrypted.",
        dir.display()
    )
}

/// Resolve on Ctrl-C or SIGTERM.
pub(super) async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

type Task = tokio::task::JoinHandle<Result<()>>;

/// Wait for `stop`, or for a background task to end — which they never do on
/// their own. The process then exits with the reason (so a service manager
/// restarts it) instead of carrying on half-dead, e.g. syncing replicas while
/// the Markdown mirror silently stopped. Returns the tasks still running.
async fn supervise(
    stop: impl std::future::Future<Output = ()>,
    mut live: Task,
    mut mirror: Option<Task>,
) -> (Result<()>, Option<Task>, Option<Task>) {
    type Joined = std::result::Result<Result<()>, tokio::task::JoinError>;
    enum Ended {
        Stop,
        Live(Joined),
        Mirror(Joined),
    }
    let ended = {
        let mirror_done = async {
            match mirror.as_mut() {
                Some(t) => t.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = stop => Ended::Stop,
            r = &mut live => Ended::Live(r),
            r = mirror_done => Ended::Mirror(r),
        }
    };
    match ended {
        Ended::Stop => (Ok(()), Some(live), mirror),
        Ended::Live(r) => {
            let r = match r {
                Ok(r) => r,
                Err(e) => Err(anyhow!("the sync task failed: {e}")),
            };
            (r, None, mirror)
        }
        Ended::Mirror(r) => {
            let e = match r {
                Ok(Ok(())) => anyhow!("the Markdown mirror stopped unexpectedly"),
                Ok(Err(e)) => e.context("the Markdown mirror failed"),
                Err(e) => anyhow!("the Markdown mirror failed: {e}"),
            };
            (Err(e), Some(live), None)
        }
    }
}

pub(super) async fn sync(ctx: &Ctx, a: SyncArgs) -> Result<()> {
    let store = ctx.store()?;
    let profile = store.require()?;
    if a.no_dir {
        // The folder is given back: its .notekpr-folder goes (a sync still
        // running there takes it away as it stops).
        crate::folder_claim::release(&store);
        store.update(|p| p.sync.mirror_dir = None)?;
        crate::out!("mirroring disabled (existing files are left in place)");
        return Ok(());
    }
    let dir = match a.dir.clone().or(profile.sync.mirror_dir.clone()) {
        Some(d) => {
            Some(std::path::absolute(&d).with_context(|| format!("resolving {}", d.display()))?)
        }
        None => None,
    };
    // A remembered mirror directory that is gone is never re-created
    // silently: every note in it would look deleted.
    if a.dir.is_none()
        && !a.restore_missing
        && let Some(d) = &dir
        && d.symlink_metadata().is_err()
    {
        bail!(
            "the remembered mirror directory {} does not exist (moved, renamed or not mounted?). Nothing was \
             changed. Put it back and start again, use --dir to mirror somewhere else, --restore-missing to write \
             a fresh copy there, or `notekpr sync --no-dir` to stop mirroring",
            d.display()
        );
    }
    let mirror_opts = MirrorOptions {
        allow_mass_delete: a.allow_mass_delete,
        restore_missing: a.restore_missing,
        take_over: a.take_over,
        ..Default::default()
    };
    if let Some(d) = &dir
        && a.dir.is_some()
    {
        // A folder named here follows the same rules as `notekpr setup`'s
        // and the desktop app's.
        crate::setup::check_new_folder(d, &ctx.dirs, &ctx.profile, a.take_over)?;
        if let Some(cloud) = crate::setup::cloud_synced(d) {
            ui::warn(&format!(
                "{} is synced by {cloud}: it would upload the decrypted notes, and two tools syncing the \
                 same files fight over them",
                d.display()
            ));
        }
    }
    if let Some(d) = &dir {
        // Confirmed once per directory, not once per profile.
        if !profile.sync.plaintext_confirmed(d) && !a.plaintext_ok {
            eprintln!("{}\n", plaintext_note(d));
            if !ui::stdin_is_tty() {
                bail!(
                    "writing decrypted files to {} must be confirmed once: re-run with --plaintext-ok",
                    d.display()
                );
            }
            let answer = ui::prompt_line("Type 'yes' to enable the plaintext mirror: ")?;
            if answer != "yes" {
                bail!(
                    "cancelled; run `notekpr sync` without --dir to keep only encrypted local copies"
                );
            }
        } else if a.dir.is_some() {
            ui::status(&plaintext_note(d));
        }
        if a.dir.is_none() {
            // Plain `sync` reuses the remembered mirror: say so.
            ui::status(&format!(
                "mirroring decrypted files into {} (remembered from an earlier `sync --dir`; \
                 `notekpr sync --no-dir` stops that)",
                d.display()
            ));
        }
        store.update(|p| {
            p.sync.confirm_plaintext(d);
            p.sync.mirror_dir = Some(d.clone());
        })?;
    }
    if a.once {
        return sync_once(ctx, &a.vaults, dir.as_deref(), mirror_opts, None).await;
    }
    let hub = sync_hub(ctx, &a.vaults).await?;

    // While running, changing commands are handed to us (they can't open
    // the local copies we own).
    let _control = serve_control(ctx, &hub, None).await;
    let (stop_tx, stop_rx) = watch::channel(false);
    let live = tokio::spawn(livesync::run(hub.clone(), stop_rx.clone()));
    let mirror_task = match &dir {
        Some(d) => {
            let mut m = Mirror::with_options(hub.clone(), d, mirror_opts).await?;
            m.reconcile_all(false).await?;
            ui::status(&format!(
                "mirroring {} vault(s) into {}",
                hub.vault_ids().len(),
                d.display()
            ));
            Some(tokio::spawn(m.run(stop_rx.clone())))
        }
        None => {
            ui::status(
                "keeping encrypted local copies in sync (no plaintext mirror; use --dir to add one)",
            );
            None
        }
    };
    ui::status("press Ctrl-C to stop");
    let (result, live, mirror_task) = supervise(shutdown_signal(), live, mirror_task).await;
    if let Err(e) = &result {
        ui::warn(&format!("stopping: {e:#}"));
    }
    let _ = stop_tx.send(true);
    if let Some(t) = mirror_task {
        let _ = tokio::time::timeout(Duration::from_secs(5), t).await;
    }
    if let Some(t) = live {
        let _ = tokio::time::timeout(Duration::from_secs(5), t).await;
    }
    for id in hub.vault_ids() {
        let _ = tokio::time::timeout(Duration::from_secs(10), hub.push(&id)).await;
    }
    // The editing session ends with the process: keep a revision of what changed.
    hub.snapshot_idle(Duration::ZERO, livesync::SESSION_MIN_UPDATES)
        .await;
    hub.save_all().await;
    ui::status("stopped");
    result
}

async fn sync_hub(ctx: &Ctx, vaults: &[String]) -> Result<Arc<Hub>> {
    Hub::start(
        ctx.session()?,
        HubOptions {
            vaults: vaults.to_vec(),
            read_only: false,
            offline_ok: true,
            catch_up: true,
            detached: false,
            quick_notes: false,
            shared_device: false,
        },
    )
    .await
}

/// `sync --once`: catch up, take in what changed in the Markdown folder
/// `dir` (if any) and write what changed elsewhere, push, report.
pub(crate) async fn sync_once(
    ctx: &Ctx,
    vaults: &[String],
    dir: Option<&Path>,
    mirror_opts: MirrorOptions,
    claim: Option<std::sync::Arc<crate::folder_claim::FolderClaim>>,
) -> Result<()> {
    let hub = sync_hub(ctx, vaults).await?;
    if let Some(d) = dir {
        let mut m = match claim {
            Some(c) => Mirror::with_claim(hub.clone(), c, mirror_opts).await?,
            None => Mirror::with_options(hub.clone(), d, mirror_opts).await?,
        };
        let mut r = m.reconcile_all(true).await?;
        if r.held > 0
            && ui::confirm(&format!(
                "{} mirrored file(s) disappeared at once (see above). Move the notes to the trash?",
                r.held
            ))
        {
            m.set_options(MirrorOptions {
                allow_mass_delete: true,
                ..mirror_opts
            });
            r = m.reconcile_all(true).await?;
        }
        ui::status(&format!(
            "mirror: {} edit(s) and {} new file(s) uploaded, {} moved, {} trashed, {} file(s) written, {} conflict copies",
            r.ingested, r.created, r.renamed, r.trashed, r.written, r.conflicts
        ));
        if r.held > 0 {
            ui::warn(&format!(
                "{} missing file(s) were NOT moved to the trash (held for safety)",
                r.held
            ));
        }
    }
    let mut pending = 0;
    let mut read_only = false;
    let mut held = None;
    let mut full = Vec::new();
    for id in hub.vault_ids() {
        match hub.sync_vault(&id).await {
            Ok(o) => {
                pending += o.remaining;
                read_only |= o.read_only;
                held = held.or(o.held);
                if o.vault_full
                    && let Some(v) = hub.get(&id)
                {
                    let g = v.lock().await;
                    full.push(if g.is_quick_notes() {
                        "your quick notes".to_string()
                    } else {
                        format!("'{}' [{id}]", g.name())
                    });
                }
            }
            Err(e) => ui::warn(&format!("vault {id}: {e:#}")),
        }
    }
    if read_only {
        ui::warn(&format!(
            "the server is read-only right now: {pending} change(s) stay queued and are uploaded when it accepts changes again"
        ));
    }
    if let Some(h) = held {
        ui::warn(&h.explain(pending));
    }
    if !full.is_empty() {
        ui::warn(&format!(
            "full, so its changes stay queued until it has room (delete something in it for good, or ask your administrator to raise its limit, giving the id): {}",
            full.join(", ")
        ));
    }
    hub.snapshot_idle(Duration::ZERO, livesync::SESSION_MIN_UPDATES)
        .await;
    hub.save_all().await;
    let n = hub.vault_ids().len();
    if hub.is_online() {
        crate::out!(
            "synced {n} vault(s){}",
            if pending > 0 {
                format!("; {pending} change(s) still queued")
            } else {
                String::new()
            }
        );
    } else {
        crate::out!(
            "offline: {n} local vault(s) up to date with your edits; {pending} change(s) queued for upload"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forever() -> Task {
        tokio::spawn(async {
            std::future::pending::<()>().await;
            Ok(())
        })
    }

    #[tokio::test]
    async fn a_failing_mirror_task_stops_the_daemon_with_its_reason() {
        let mirror: Task = tokio::spawn(async { Err(anyhow!("inotify watch limit reached")) });
        let (r, live, mirror) = supervise(std::future::pending(), forever(), Some(mirror)).await;
        let e = format!("{:#}", r.unwrap_err());
        assert!(e.contains("mirror") && e.contains("inotify"), "{e}");
        assert!(mirror.is_none(), "a finished task is not awaited again");
        live.unwrap().abort();

        // A mirror that just ends is an error too; a stop signal is not.
        let mirror: Task = tokio::spawn(async { Ok(()) });
        let (r, live, _) = supervise(std::future::pending(), forever(), Some(mirror)).await;
        assert!(r.is_err());
        live.unwrap().abort();
        let (r, live, mirror) = supervise(async {}, forever(), Some(forever())).await;
        assert!(r.is_ok());
        live.unwrap().abort();
        mirror.unwrap().abort();
        // The live loop failing (session revoked) is reported as such.
        let live: Task = tokio::spawn(async { Err(anyhow!("session revoked")) });
        let (r, live, _) = supervise(std::future::pending(), live, None).await;
        assert!(format!("{:#}", r.unwrap_err()).contains("revoked"));
        assert!(live.is_none());
    }
}
