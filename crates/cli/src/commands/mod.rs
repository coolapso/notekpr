//! Implementations of the CLI commands (thin wrappers over the library).

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use notekpr_core::engine::PinStatus;
use notekpr_core::protocol::Role;
use serde::Serialize;
use serde_json::json;

use crate::account;
use crate::api::ApiError;
use crate::audit::AuditLog;
use crate::cli::*;
use crate::control;
use crate::hub::{Hub, HubOptions};
use crate::manage;
use crate::note_shares;
use crate::ops;
use crate::profile::{Dirs, ProfileLock, ProfileStore};
use crate::session::Session;
use crate::{fsutil, recover, transfer, ui};

mod agents;
mod comments;
mod documents;
mod invitations;
mod quick;
mod status;
mod sync;
mod trash;
mod vaults;

use agents::{agent, gateway_cmd};
use comments::{comments, mentions, shared_comments};
use documents::{cat, ls, write};
use invitations::invitations_cmd;
use quick::{quick, shapes};
use status::{devices, login, status};
use sync::sync;
use trash::{history, trash};
use vaults::vault;

pub(crate) use status::sign_in;
pub(crate) use sync::{plaintext_note, sync_once};

pub struct Ctx {
    pub dirs: Dirs,
    pub profile: String,
    pub json: bool,
    /// Another process (a sync daemon, the gateway) owns this profile's
    /// local data: read its local copies, never write them.
    pub detached: bool,
    /// Run by that process for another one ([`control`]): use its hub.
    pub attached: Option<Arc<Hub>>,
    /// The hubs the command opened, which keep public copies current
    /// before it ends ([`Hub::settle_public`]).
    pub hubs: Arc<std::sync::Mutex<Vec<Arc<Hub>>>>,
}

impl Ctx {
    pub(crate) fn store(&self) -> Result<ProfileStore> {
        ProfileStore::new(&self.dirs, &self.profile)
    }

    pub(crate) fn session(&self) -> Result<Arc<Session>> {
        Ok(Arc::new(Session::open(&self.dirs, &self.profile)?))
    }

    /// A hub for one-shot commands: catches up and pushes the given vaults
    /// (or, detached, only reads the local copies).
    pub(crate) async fn hub(&self, vaults: &[&str]) -> Result<Arc<Hub>> {
        self.open_hub(vaults, false).await
    }

    /// A hub with the person's quick notes open (made the first time), and
    /// `vaults` too.
    async fn hub_with_quick_notes(&self, vaults: &[&str]) -> Result<Arc<Hub>> {
        self.open_hub(vaults, true).await
    }

    async fn open_hub(&self, vaults: &[&str], quick_notes: bool) -> Result<Arc<Hub>> {
        if let Some(hub) = &self.attached {
            for v in vaults {
                if hub.resolve(v).await.is_err() {
                    bail!(
                        "the running notekpr process (sync daemon or gateway) doesn't keep vault '{v}' on \
                         this device; stop it, or run it for this vault too"
                    );
                }
            }
            return Ok(hub.clone());
        }
        let opts = HubOptions {
            vaults: vaults.iter().map(|s| s.to_string()).collect(),
            read_only: false,
            offline_ok: true,
            catch_up: !self.detached,
            detached: self.detached,
            quick_notes,
            shared_device: false,
        };
        let hub = Hub::start(self.session()?, opts).await?;
        if !self.detached {
            self.hubs.lock().unwrap().push(hub.clone());
        }
        Ok(hub)
    }

    fn print_json(&self, v: &impl Serialize) {
        crate::out!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    }
}

/// How a command uses the profile's local data (see [`ProfileLock`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    /// Only the server and the profile file.
    Free,
    /// Reads local copies: if a daemon owns them, read them without syncing.
    Read,
    /// Changes local copies: needs the lock (waits briefly for it).
    Write,
    /// Owns the local copies while running (sync, gateway).
    Daemon,
}

fn access(c: &Command) -> Access {
    match c {
        // It takes the profile it chooses itself, once signed in.
        Command::Setup(_)
        | Command::Login(_)
        | Command::ExportEncrypted { .. }
        | Command::Profiles
        | Command::Devices(_)
        | Command::Recovery(_)
        | Command::Shared(_)
        | Command::Invitations(
            InvitationsCmd::Accept { .. }
            | InvitationsCmd::Decline { .. }
            | InvitationsCmd::Cancel { .. },
        )
        | Command::Agent(_)
        | Command::Completions { .. } => Access::Free,
        Command::Logout { forget, .. } => {
            if *forget {
                Access::Write
            } else {
                Access::Free
            }
        }
        Command::Status
        | Command::Ls { .. }
        | Command::Cat { .. }
        | Command::Search { .. }
        | Command::Backlinks { .. }
        | Command::Export { .. }
        | Command::Recover(_)
        | Command::NoteShares { .. }
        | Command::PublicNotes { .. }
        | Command::Trash(TrashCmd::List { .. })
        | Command::Vault(VaultCmd::List) => Access::Read,
        Command::History(h) => match h.cmd {
            Some(HistoryCmd::Restore { .. }) => Access::Write,
            _ => Access::Read,
        },
        Command::Quick(q) if q.list => Access::Read,
        Command::Shapes(ShapesCmd::Ls | ShapesCmd::Export { .. }) => Access::Read,
        Command::Comments(CommentsCmd::List { .. }) | Command::Mentions(_) => Access::Read,
        Command::Sync(a) if a.no_dir => Access::Free,
        Command::Sync(a) if a.once => Access::Write,
        Command::Sync(_) => Access::Daemon,
        Command::Gateway(a) if matches!(a.cmd, Some(GatewayCmd::Token { .. })) => Access::Free,
        Command::Gateway(_) => Access::Daemon,
        _ => Access::Write,
    }
}

/// How long a one-shot command waits for another one to finish.
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// Take the profile lock the command needs. Returns the guard (held until
/// the command ends) and whether to work detached (read-only view).
async fn lock_profile(
    dirs: &Dirs,
    profile: &str,
    access: Access,
) -> Result<(Option<ProfileLock>, bool)> {
    let in_use = || {
        anyhow!(
            "profile '{profile}' is in use by another notekpr process (a running `sync` daemon or \
             `gateway`); two processes would overwrite each other's local copies. Edit the mirrored files or use \
             the gateway instead, or stop that process and try again"
        )
    };
    match access {
        Access::Free => Ok((None, false)),
        Access::Daemon => match ProfileLock::try_acquire(dirs, profile)? {
            Some(l) => Ok((Some(l), false)),
            None => Err(in_use()),
        },
        // Reading never waits: the owner keeps the local copies current.
        Access::Read => match ProfileLock::try_acquire(dirs, profile)? {
            Some(l) => Ok((Some(l), false)),
            None => {
                ui::status(
                    "another notekpr process (sync daemon or gateway) keeps this profile in sync; showing its \
                     local copies (read-only)",
                );
                Ok((None, true))
            }
        },
        // Another one-shot command usually finishes within moments.
        Access::Write => match ProfileLock::acquire_within(dirs, profile, LOCK_WAIT).await? {
            Some(l) => Ok((Some(l), false)),
            None => Err(in_use()),
        },
    }
}

/// Upload what is queued (one vault, or all), then count what still exists
/// only here: queued and oversized updates, attachments not uploaded.
/// `None` if that could not be checked (signed out, no keys).
async fn push_and_count_unsynced(ctx: &Ctx, vault: Option<&str>) -> Option<usize> {
    let refs: Vec<&str> = vault.into_iter().collect();
    let hub = match ctx.hub(&refs).await {
        Ok(h) => h,
        Err(e) => {
            tracing::debug!("cannot check for unsynced changes: {e:#}");
            return None;
        }
    };
    let mut n = 0;
    for v in hub.vaults() {
        let g = v.lock().await;
        n += g.replica.pending.len() + g.outbox.held_count() + g.pending_blobs.len();
    }
    Some(n)
}

fn local_vault_ids(data_dir: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read_dir(data_dir.join("vaults"))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .filter(|n| crate::store::valid_id(n))
                .collect()
        })
        .unwrap_or_default()
}

/// This profile's mirror folders of `ids`, if they are to be deleted too
/// (`--remove-mirror`, or confirmed on a terminal); otherwise says that they
/// stay and returns `None`.
fn mirror_folders_to_remove(
    ctx: &Ctx,
    ids: &std::collections::BTreeSet<String>,
    yes: bool,
    remove_mirror: bool,
) -> Result<Option<Vec<std::path::PathBuf>>> {
    let Some(root) = ctx.store()?.load()?.and_then(|p| p.sync.mirror_dir) else {
        return Ok(None);
    };
    let folders = crate::mirror::mirrored_folders(&root, ids);
    if folders.is_empty() {
        return Ok(None);
    }
    let list = folders
        .iter()
        .map(|f| f.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let remove = remove_mirror
        || (!yes
            && ui::confirm(&format!(
                "Also delete the decrypted Markdown files in {list}?"
            )));
    if !remove {
        ui::status(&format!(
            "the decrypted Markdown files in {list} were left in place; delete them yourself if you no longer \
             need them (or use --remove-mirror)"
        ));
        return Ok(None);
    }
    Ok(Some(folders))
}

fn remove_mirror_folders(folders: &[std::path::PathBuf]) {
    for f in folders {
        match std::fs::remove_dir_all(f) {
            Ok(()) => ui::status(&format!("deleted {}", f.display())),
            Err(e) => ui::warn(&format!("could not delete {}: {e}", f.display())),
        }
        // The mirror directory itself goes too once it is empty.
        if let Some(root) = f.parent() {
            let _ = std::fs::remove_dir(root);
        }
    }
}

fn op<T>(r: ops::OpResult<T>) -> Result<T> {
    r.map_err(|e| anyhow!("{e}"))
}

fn confirm_or_flag(yes: bool, prompt: &str) -> Result<()> {
    if yes || ui::confirm(prompt) {
        return Ok(());
    }
    if !ui::stdin_is_tty() {
        bail!("not confirmed (pass --yes to run non-interactively)");
    }
    bail!("cancelled")
}

pub async fn run(cli: Cli) -> Result<()> {
    // Needs no profile, nor a home directory (packages run it while building).
    if let Command::Completions { shell } = cli.command {
        print_completions(shell);
        return Ok(());
    }
    run_in(cli, Dirs::from_env()?).await
}

/// `notekpr completions`: the script, printed like any command's output.
fn print_completions(shell: CompletionShell) {
    let mut script = Vec::new();
    write_completions(shell, &mut script);
    ui::out_text(&String::from_utf8_lossy(&script));
}

/// [`run`] with explicit configuration and data roots (tests).
pub async fn run_in(cli: Cli, dirs: Dirs) -> Result<()> {
    ui::set_quiet(cli.quiet);
    let access = access(&cli.command);
    // A running daemon owns the profile: it runs changing commands, right
    // away. Otherwise whoever holds it is another one-shot command, which is
    // waited for (it usually finishes within moments).
    let mut free = None;
    if access == Access::Write {
        free = ProfileLock::try_acquire(&dirs, &cli.profile)?;
        if free.is_none() && control::forward(&dirs, cli.clone()).await? {
            return Ok(());
        }
    }
    // Held until the command returns; released by the OS on exit or crash.
    let got = match free {
        Some(l) => Ok((Some(l), false)),
        None => lock_profile(&dirs, &cli.profile, access).await,
    };
    let (_lock, detached) = match got {
        Ok(l) => l,
        // A daemon that started meanwhile.
        Err(e) if access == Access::Write => {
            return match control::forward(&dirs, cli).await? {
                true => Ok(()),
                false => Err(e),
            };
        }
        Err(e) => return Err(e),
    };
    let hubs: Arc<std::sync::Mutex<Vec<Arc<Hub>>>> = Default::default();
    let ctx = Ctx {
        dirs,
        profile: cli.profile.clone(),
        json: cli.json,
        detached,
        attached: None,
        hubs: hubs.clone(),
    };
    // Boxed: every command's future is in it, too big for a small stack
    // (a test's thread, unoptimized).
    let done = Box::pin(execute(ctx, cli.command)).await;
    if done.is_ok() {
        let opened: Vec<Arc<Hub>> = std::mem::take(&mut *hubs.lock().unwrap());
        for hub in opened {
            hub.settle_public().await;
        }
    }
    done
}

/// Whether a command changes the profile's local copies (and so needs them
/// to itself, or the process that owns them to run it).
pub fn changes_local_copies(c: &Command) -> bool {
    access(c) == Access::Write
}

/// Run a changing command for another process, on this daemon's `hub`
/// ([`control`]): what it prints is returned, `stdin` is what it reads.
/// (Boxed: the daemons that call it are commands too.)
pub fn run_for_other(
    cli: Cli,
    dirs: Dirs,
    hub: Arc<Hub>,
    stdin: Option<Vec<u8>>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = (Result<()>, ui::Captured)> + Send>> {
    Box::pin(async move {
        let ctx = Ctx {
            dirs,
            profile: cli.profile.clone(),
            json: cli.json,
            detached: false,
            attached: Some(hub),
            hubs: Default::default(),
        };
        ui::capture(stdin, cli.quiet, execute(ctx, cli.command)).await
    })
}

async fn execute(ctx: Ctx, command: Command) -> Result<()> {
    match command {
        Command::Setup(a) => crate::setup::run(&ctx, a).await,
        Command::Login(a) => login(&ctx, a).await,
        Command::Logout {
            forget,
            yes,
            remove_mirror,
        } => {
            let mut mirror = None;
            if forget {
                // Upload what can be uploaded first; say what would be lost.
                let unsynced = push_and_count_unsynced(&ctx, None).await;
                let mut prompt =
                    "Remove this device from your account and delete all local data of this profile?"
                        .to_string();
                match unsynced {
                    Some(0) => {}
                    Some(n) => {
                        ui::warn(&format!(
                            "{n} local change(s) could not be uploaded (offline, or refused by the server) and \
                             will be LOST"
                        ));
                        prompt =
                            format!("{n} change(s) were never uploaded and will be lost. {prompt}");
                    }
                    None => ui::warn(
                        "could not check for changes that were never uploaded (signed out or offline?); any \
                         would be lost",
                    ),
                }
                confirm_or_flag(yes, &prompt)?;
                let ids = local_vault_ids(&ctx.store()?.data_dir());
                mirror = mirror_folders_to_remove(&ctx, &ids, yes, remove_mirror)?;
            }
            account::logout(&ctx.dirs, &ctx.profile, forget).await?;
            if let Some(folders) = mirror {
                remove_mirror_folders(&folders);
            }
            crate::out!(
                "{}",
                if forget {
                    "Signed out; this device and its local data were removed."
                } else {
                    "Signed out."
                }
            );
            Ok(())
        }
        Command::DeleteAccount { yes, remove_mirror } => {
            let server = ctx.store()?.load()?.map(|p| p.server).unwrap_or_default();
            confirm_or_flag(
                yes,
                &format!(
                    "Delete your account on {server} for good? The vaults only you own go — the server refuses while \
                     other people are in one: make someone else an owner of it (vault share <vault> <person> \
                     --role owner) or delete it first —, you leave the others, and your quick notes, agents and \
                     devices go too; this profile's local data is deleted. Signing in again starts a new, empty \
                     account. (To keep your notes, first: notekpr export --out notes.zip)"
                ),
            )?;
            let ids = local_vault_ids(&ctx.store()?.data_dir());
            let mirror = mirror_folders_to_remove(&ctx, &ids, yes, remove_mirror)?;
            account::delete_account(&ctx.dirs, &ctx.profile).await?;
            if let Some(folders) = mirror {
                remove_mirror_folders(&folders);
            }
            crate::out!("Your account was deleted, and this profile with it.");
            Ok(())
        }
        Command::Status => status(&ctx).await,
        Command::Profiles => {
            for p in ctx.dirs.profiles() {
                let store = ProfileStore::new(&ctx.dirs, &p)?;
                match store.load() {
                    Ok(Some(pr)) => crate::out!(
                        "{p:<16} {:<6} {:<24} {}",
                        pr.kind.as_str(),
                        pr.display_name.unwrap_or_default(),
                        pr.server
                    ),
                    _ => crate::out!("{p:<16} (unreadable)"),
                }
            }
            Ok(())
        }
        Command::Devices(c) => devices(&ctx, c).await,
        Command::Recovery(RecoveryCmd::Rotate { yes }) => {
            let s = ctx.session()?;
            confirm_or_flag(
                yes,
                "Create a new recovery key? The current one will stop working.",
            )?;
            let rk = manage::rotate_recovery(&s).await?;
            show_recovery_key(&rk);
            Ok(())
        }
        Command::Vault(c) => vault(&ctx, c).await,
        Command::Ls {
            vault,
            folder,
            recursive,
        } => ls(&ctx, &vault, folder.as_deref(), recursive).await,
        Command::Cat { vault, path } => cat(&ctx, &vault, &path).await,
        Command::ShareNote {
            vault,
            path,
            user,
            role,
            accept_new_key,
            without_comments,
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let role = match role {
                ShareRole::Editor => Role::Editor,
                ShareRole::Viewer => Role::Viewer,
            };
            let out = match note_shares::share_or_invite(
                &hub.session,
                &v,
                &path,
                &user,
                role.clone(),
                accept_new_key,
                !without_comments,
            )
            .await?
            {
                note_shares::NoteShared::Done(out) => out,
                note_shares::NoteShared::Invited(who) => {
                    crate::out!(
                        "invited {who} to '{path}' as {}{}: they get it once they accept, and nothing else in the vault",
                        role.as_str(),
                        if without_comments {
                            ""
                        } else {
                            ", with its comments so far"
                        }
                    );
                    return Ok(());
                }
            };
            if !without_comments {
                let n = note_shares::carry_comments(&v, &path).await?;
                if n > 0 {
                    let id = v.lock().await.id().to_string();
                    report_push(hub.local_changed(&id, vec![], false).await);
                    crate::out!("its {n} comment record(s) go with it");
                }
            }
            if out.updated_role {
                crate::out!(
                    "'{path}' is now shared with {} as {}",
                    out.user.display_name,
                    role.as_str()
                );
            } else {
                crate::out!(
                    "shared '{path}' with {} as {} (they cannot see anything else in the vault)",
                    out.user.display_name,
                    role.as_str()
                );
            }
            match (&out.fingerprint, out.pin) {
                (Some(fp), Some(PinStatus::New)) => crate::out!(
                    "Their key fingerprint: {fp} (now pinned; compare it with them over a trusted channel)"
                ),
                (Some(fp), _) => {
                    crate::out!("Their key fingerprint: {fp} (matches the pinned one)")
                }
                _ => {}
            }
            Ok(())
        }
        Command::Publish { vault, path } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let address = crate::public::publish(&hub, &v, &path).await?;
            if ctx.json {
                ctx.print_json(&serde_json::json!({ "path": path, "link": address }));
            } else {
                crate::out!("{address}");
                ui::status(&format!(
                    "'{path}' is public: anyone with this link can read it. `notekpr unpublish` turns it off."
                ));
            }
            Ok(())
        }
        Command::Unpublish { vault, path } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            crate::public::unpublish(&hub, &v, &path).await?;
            crate::out!("'{path}' isn't public any more: its link stopped working");
            Ok(())
        }
        Command::PublicNotes { vault } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let list = crate::public::list(&hub, &v).await?;
            if ctx.json {
                let rows: Vec<_> = list
                    .iter()
                    .map(|l| {
                        serde_json::json!({
                            "path": l.path,
                            "made_by": l.made_by,
                            "updated_at": l.updated_at,
                            "link": l.address,
                        })
                    })
                    .collect();
                ctx.print_json(&rows);
            } else if list.is_empty() {
                crate::out!("no public notes");
            } else {
                for l in list {
                    crate::out!(
                        "{}\t{}\t{}",
                        l.path,
                        l.made_by,
                        l.address
                            .unwrap_or_else(|| "(only its maker has the link)".into())
                    );
                }
            }
            Ok(())
        }
        Command::UnshareNote { vault, path, user } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let u = note_shares::unshare_note(&hub.session, &v, &path, &user).await?;
            crate::out!(
                "stopped sharing '{path}' with {}; the note's key was rotated",
                u.display_name
            );
            Ok(())
        }
        Command::RotateNoteKey { vault, path } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let (vid, nid) = {
                let g = v.lock().await;
                manage::require_owner(&g)?;
                let (_, e) = g.find_note(&path)?;
                if !g.replica.is_shared_object(&e.id) {
                    bail!("'{path}' is not shared individually");
                }
                (g.id().to_string(), e.id.clone())
            };
            note_shares::rotate_note_key(&hub.session, &v, &vid, &nid).await?;
            crate::out!("the key of '{path}' was renewed for its current recipients");
            Ok(())
        }
        Command::NoteShares { vault, path } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let (vid, nid, shared) = {
                let g = v.lock().await;
                let (_, e) = g.find_note(&path)?;
                (
                    g.id().to_string(),
                    e.id.clone(),
                    g.replica.is_shared_object(&e.id),
                )
            };
            if !shared {
                crate::out!("'{path}' is not shared individually");
                return Ok(());
            }
            let list = note_shares::note_shares(&hub.session, &vid, &nid).await?;
            if ctx.json {
                ctx.print_json(&list.iter().map(|s| json!({ "user_id": s.user.id, "name": s.user.display_name, "role": s.role })).collect::<Vec<_>>());
            } else {
                for s in list {
                    crate::out!(
                        "{:<8} {}{}",
                        s.role.as_str(),
                        s.user.display_name,
                        s.user.email.map(|e| format!(" <{e}>")).unwrap_or_default()
                    );
                }
            }
            Ok(())
        }
        Command::Invitations(c) => invitations_cmd(&ctx, c).await,
        Command::Shared(c) => {
            let s = ctx.session()?;
            match c {
                SharedCmd::List => {
                    let list = note_shares::shared_with_me(&s).await?;
                    if ctx.json {
                        ctx.print_json(&list.iter().map(|n| {
                            let mut j = json!({ "id": n.info.object_id, "vault_id": n.info.vault_id, "title": n.title, "icon": n.icon, "role": n.info.role, "owner": n.info.owner.display_name });
                            if n.picture {
                                j["picture"] = json!(true);
                            }
                            j
                        }).collect::<Vec<_>>());
                    } else if list.is_empty() {
                        crate::out!("no notes are shared with you individually");
                    } else {
                        for n in list {
                            crate::out!(
                                "{:<34} {:<6} {:<24} {}",
                                n.info.object_id,
                                n.info.role.as_str(),
                                n.info.owner.display_name,
                                match ui::icon_text(n.icon.as_deref(), n.picture) {
                                    Some(i) => format!("{i} {}", n.title),
                                    None => n.title,
                                }
                            );
                        }
                    }
                }
                SharedCmd::Cat { note } => {
                    let (_, text) = note_shares::read_shared(&s, &note).await?;
                    ui::out_text(&text);
                }
                SharedCmd::Write { note, append } => {
                    let mut data = String::new();
                    std::io::stdin()
                        .read_to_string(&mut data)
                        .context("reading stdin")?;
                    let n = note_shares::write_shared(&s, &note, &data, append).await?;
                    crate::ui::status(&format!("updated '{}'", n.title));
                }
                SharedCmd::Comments(c) => shared_comments(&ctx, &s, c).await?,
            }
            Ok(())
        }
        Command::Write {
            vault,
            path,
            attachment,
            append,
            if_match,
        } => write(&ctx, &vault, &path, attachment, append, if_match.as_deref()).await,
        Command::Quick(a) => quick(&ctx, a).await,
        Command::Shapes(c) => shapes(&ctx, c).await,
        Command::Comments(c) => comments(&ctx, c).await,
        Command::Mentions(a) => mentions(&ctx, a).await,
        Command::Mkdir { vault, path } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let vid = {
                let mut g = v.lock().await;
                g.create_folder(&path)?;
                g.save()?;
                g.id().to_string()
            };
            report_push(hub.local_changed(&vid, vec![], true).await);
            Ok(())
        }
        Command::Mv {
            vault,
            from,
            to,
            to_vault: Some(target),
            ..
        } => {
            let hub = ctx.hub(&[&vault, &target]).await?;
            let (folder, name) = if to.is_empty() || to.ends_with('/') {
                (to.trim_end_matches('/').to_string(), None)
            } else {
                let to = to.trim_matches('/');
                (
                    notekpr_core::paths::parent(to).to_string(),
                    Some(notekpr_core::paths::title(to).to_string()),
                )
            };
            let m = op(ops::move_to_vault(
                &hub,
                Some(&vault),
                &from,
                &target,
                &folder,
                name.as_deref(),
            )
            .await)?;
            if ctx.json {
                ctx.print_json(&m);
                return Ok(());
            }
            let tname = hub.resolve(&m.vault).await?.lock().await.name().to_string();
            if m.kind == notekpr_core::doc::EntryKind::Folder {
                crate::out!(
                    "moved to '{tname}': {}/ ({} notes, {} files)",
                    m.path,
                    m.notes,
                    m.attachments
                );
            } else {
                crate::out!("moved to '{tname}': {}", m.path);
            }
            if !m.removed {
                ui::warn(&format!(
                    "the copy in '{tname}' isn't on the server yet, so the original stays in '{vault}'"
                ));
            }
            Ok(())
        }
        Command::Mv {
            vault,
            from,
            to,
            update_links,
            to_vault: None,
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            // Recipients of a shared note see its new name (ops does it).
            let out = op(ops::move_document(&hub, &vault, &from, &to, update_links).await)?;
            if ctx.json {
                ctx.print_json(&out);
                return Ok(());
            }
            crate::out!("moved to {}", out.to);
            for f in &out.attachments {
                crate::out!("  with {f}");
            }
            Ok(())
        }
        Command::Icon {
            vault,
            path,
            icon,
            remove,
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            let icon = if remove { None } else { icon };
            let (_, id) = op(ops::set_icon(&hub, &vault, &path, icon.as_deref()).await)?;
            let v = hub.resolve(&vault).await?;
            note_shares::refresh_meta(&hub.session, &v, &id).await?;
            match icon {
                Some(i) => crate::out!("{i} {path}"),
                None => crate::out!("removed the icon of {path}"),
            }
            Ok(())
        }
        Command::Order {
            vault,
            path,
            before,
            after,
            reset,
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            if reset {
                let n = op(ops::sort_folder(&hub, &vault, &path).await)?;
                crate::out!("{path}: A–Z ({n} item(s) had a place set by hand)");
                return Ok(());
            }
            let (other, after) = match (before, after) {
                (Some(o), _) => (o, false),
                (None, Some(o)) => (o, true),
                (None, None) => bail!("say where: --before OTHER or --after OTHER"),
            };
            op(ops::place(&hub, &vault, &path, &other, after).await)?;
            let side = if after { "after" } else { "before" };
            crate::out!("{path} is now {side} {other}");
            Ok(())
        }
        Command::Rm { vault, path } => {
            let hub = ctx.hub(&[&vault]).await?;
            let (_, ids) = op(ops::delete_document(&hub, &vault, &path).await)?;
            crate::out!(
                "moved {} item(s) to the trash (restore with `notekpr trash restore`)",
                ids.len()
            );
            Ok(())
        }
        Command::Trash(c) => trash(&ctx, c).await,
        Command::Search {
            query,
            vault,
            limit,
        } => {
            let q = query.join(" ");
            let refs: Vec<&str> = vault.as_deref().into_iter().collect();
            let hub = ctx.hub(&refs).await?;
            let hits = op(ops::search(&hub, &q, vault.as_deref(), limit).await)?;
            if ctx.json {
                ctx.print_json(&hits);
            } else if hits.is_empty() {
                crate::out!("no matches");
            } else {
                for h in hits {
                    crate::out!(
                        "{}:{}  ({:.1})\n    {}",
                        h.vault_name,
                        h.path,
                        h.score,
                        h.snippet
                    );
                }
            }
            Ok(())
        }
        Command::Backlinks { vault, path } => {
            let hub = ctx.hub(&[&vault]).await?;
            let docs = op(ops::backlinks(&hub, &vault, &path).await)?;
            if ctx.json {
                ctx.print_json(&docs);
            } else {
                for d in docs {
                    crate::out!("{}", d.path);
                }
            }
            Ok(())
        }
        Command::History(h) => history(&ctx, h).await,
        Command::Export {
            vault: Some(vault),
            out,
            force,
            ..
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let r = transfer::export(&hub, &v, &out, force).await?;
            print_transfer("exported", &r);
            Ok(())
        }
        Command::Export {
            vault: None,
            out,
            force,
            skip,
            no_quick_notes,
        } => {
            let hub = ctx.hub(&[]).await?;
            let r = transfer::export_account(&hub, &out, force, &skip, !no_quick_notes).await?;
            print_account_transfer("exported", &r, &out);
            Ok(())
        }
        Command::ExportEncrypted { out, force } => {
            if out.exists() && !force {
                bail!("{} exists (use --force to replace it)", out.display());
            }
            let s = ctx.session()?;
            let export = recover::download_export(&s).await?;
            let json = serde_json::to_vec(&export)?;
            fsutil::write_atomic(&out, &json, true)
                .with_context(|| format!("writing {}", out.display()))?;
            crate::out!(
                "Saved an encrypted export of {} vault(s) and {} shared note(s) to {} ({}). Keep it with your \
                 backups; `notekpr recover --from {}` turns it into Markdown files with your recovery key.",
                export.vaults.len(),
                export.shared_notes.len(),
                out.display(),
                ui::fmt_size(json.len() as u64),
                out.display()
            );
            Ok(())
        }
        Command::Recover(a) => recover_cmd(&ctx, a).await,
        Command::Import {
            vault: source,
            source: None,
            into,
            skip_existing,
            dry_run,
        } => {
            if into.is_some() || skip_existing {
                bail!(
                    "--into and --skip-existing are for importing into a vault: notekpr import <vault> <source>"
                );
            }
            let source = std::path::PathBuf::from(source);
            let hub = ctx.hub(&[]).await?;
            let Some(r) = transfer::import_account(&hub, &source, dry_run).await? else {
                bail!(
                    "{} isn't an export of vaults (it has no {}): to import files into a vault, name it — \
                     notekpr import <vault> {}",
                    source.display(),
                    notekpr_core::account_export::MANIFEST,
                    source.display()
                );
            };
            print_account_transfer(
                if dry_run {
                    "dry run: would import"
                } else {
                    "imported"
                },
                &r,
                &source,
            );
            Ok(())
        }
        Command::Import {
            vault,
            source: Some(source),
            into,
            skip_existing,
            dry_run,
        } => {
            let hub = ctx.hub(&[&vault]).await?;
            let v = hub.resolve(&vault).await?;
            let r = transfer::import(&hub, &v, &source, into.as_deref(), skip_existing, dry_run)
                .await?;
            print_transfer(
                if dry_run {
                    "dry run: would import"
                } else {
                    "imported"
                },
                &r,
            );
            Ok(())
        }
        Command::Sync(a) => sync(&ctx, a).await,
        Command::Agent(c) => agent(&ctx, c).await,
        Command::Gateway(a) => gateway_cmd(&ctx, a).await,
        Command::Completions { shell } => {
            print_completions(shell);
            Ok(())
        }
    }
}

/// Let changing commands be handed to this daemon ([`control`]); without it
/// they are refused while it runs, as before. A gateway logs them.
async fn serve_control(
    ctx: &Ctx,
    hub: &Arc<Hub>,
    audit: Option<Arc<AuditLog>>,
) -> Option<control::Control> {
    match control::serve(&ctx.dirs, &ctx.profile, hub.clone(), audit).await {
        Ok(c) => Some(c),
        Err(e) => {
            ui::warn(&format!(
                "other notekpr commands can't hand changes to this process: {e:#}"
            ));
            None
        }
    }
}

async fn recover_cmd(ctx: &Ctx, a: RecoverArgs) -> Result<()> {
    let mut local = false;
    let report = match &a.from {
        Some(file) => {
            let export = recover::read_export(file)?;
            let key = match &a.recovery_key_file {
                Some(f) => std::fs::read_to_string(f)
                    .with_context(|| format!("reading {}", f.display()))?,
                None => match std::env::var("NOTEKPR_RECOVERY_KEY") {
                    Ok(k) if !k.trim().is_empty() => k,
                    _ => {
                        if !ui::stdin_is_tty() {
                            bail!(
                                "no recovery key: pass --recovery-key-file or set NOTEKPR_RECOVERY_KEY"
                            );
                        }
                        ui::prompt_secret("Recovery key: ")?
                    }
                },
            };
            let account = notekpr_core::recover::unlock_with_recovery_key(&export, key.trim())
                .map_err(|e| anyhow!("the recovery key does not open this export: {e}"))?;
            recover::recover_to(&export, &account, &a.out)?
        }
        None => {
            let s = ctx.session()?;
            if a.local {
                local = true;
                recover::recover_local(&s, &a.out)?
            } else {
                match recover::download_export(&s).await {
                    Ok(export) => recover::recover_with_device(&s, &export, &a.out)?,
                    // No server (or no longer signed in): what this device has.
                    Err(e)
                        if e.downcast_ref::<ApiError>().is_some_and(|e| {
                            e.is_offline() || e.is_unauthorized() || matches!(e, ApiError::Auth(_))
                        }) =>
                    {
                        ui::warn(&format!(
                            "{e:#}; recovering from this device's local copies instead (they may miss the latest changes)"
                        ));
                        local = true;
                        recover::recover_local(&s, &a.out)?
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    };
    if ctx.json {
        ctx.print_json(&json!({
            "vaults": report.vaults,
            "files": report.files,
            "problems": report.problems,
            "source": if local { "device" } else { "export" },
        }));
    } else {
        crate::out!(
            "Recovered {} file(s) from {} vault(s) into {}{}.",
            report.files,
            report.vaults,
            a.out.display(),
            if local {
                ", from this device's copies"
            } else {
                ""
            }
        );
        if !report.problems.is_empty() {
            crate::out!("Not recovered:");
            for p in &report.problems {
                crate::out!("  - {p}");
            }
        }
        if local {
            ui::status(
                "notes shared with you one by one aren't kept on devices: only an export has them",
            );
        }
        ui::status("these files are decrypted plain text: keep the folder private");
    }
    Ok(())
}

fn show_recovery_key(rk: &str) {
    let bar = "=".repeat(72);
    eprintln!(
        "\n{bar}\n  YOUR RECOVERY KEY (shown only this once):\n\n      {rk}\n\n  Write it down or store it in a password \
         manager. It is the only way to\n  get your notes back if you lose every device. Nobody - not even the\n  \
         server administrator - can recover your notes without it.\n{bar}\n"
    );
}

fn report_push(o: crate::session::PushOutcome) {
    report_pending(
        o.remaining,
        o.offline,
        o.read_only,
        o.vault_full,
        o.held,
        false,
    );
}

/// What happens to changes saved here and not uploaded yet (`quick_notes`:
/// they were made in the quick notes).
fn report_pending(
    remaining: usize,
    offline: bool,
    read_only: bool,
    vault_full: bool,
    held: Option<crate::api::Held>,
    quick_notes: bool,
) {
    if let Some(h) = held {
        ui::status(&format!("saved locally; {}", h.explain(remaining)));
    } else if read_only {
        ui::status(&format!(
            "saved locally; the server is read-only right now: {remaining} change(s) will be uploaded when it accepts changes again"
        ));
    } else if vault_full && quick_notes {
        ui::status(&format!(
            "saved locally; your personal storage is full: {remaining} change(s) will be uploaded once it has room (delete quick notes or saved shapes, or ask your administrator for more room)"
        ));
    } else if vault_full {
        ui::status(&format!(
            "saved locally; the vault is full: {remaining} change(s) will be uploaded once it has room (delete something in it for good, or ask your administrator to raise its limit: `notekpr vault list` shows its id)"
        ));
    } else if offline || remaining > 0 {
        ui::status(&format!(
            "saved locally; {remaining} change(s) will be uploaded when the server is reachable"
        ));
    }
}

fn print_account_transfer(verb: &str, r: &transfer::AccountReport, at: &std::path::Path) {
    crate::out!(
        "{verb} {} vault(s){}{}{}: {}",
        r.vaults.len(),
        if r.vaults.is_empty() {
            String::new()
        } else {
            format!(" ({})", r.vaults.join(", "))
        },
        if r.quick_notes > 0 {
            format!(" and {} quick note(s)", r.quick_notes)
        } else {
            String::new()
        },
        if r.saved_shapes > 0 {
            format!(" and {} saved shape(s)", r.saved_shapes)
        } else {
            String::new()
        },
        at.display()
    );
    print_transfer("in all:", &r.totals);
}

fn print_transfer(verb: &str, r: &transfer::TransferReport) {
    crate::out!(
        "{verb} {} note(s), {}{} attachment(s), {} folder(s){}{}",
        r.notes,
        if r.drawings > 0 {
            format!("{} drawing(s), ", r.drawings)
        } else {
            String::new()
        },
        r.attachments,
        r.folders,
        if r.comments > 0 {
            format!(", comments on {} note(s)", r.comments)
        } else {
            String::new()
        },
        if r.unchanged > 0 {
            format!(", {} unchanged", r.unchanged)
        } else {
            String::new()
        }
    );
    for (p, why) in &r.skipped {
        ui::warn(&format!("skipped {p}: {why}"));
    }
}
