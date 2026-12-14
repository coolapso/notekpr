//! Settings: account, devices, sessions, recovery, agents, editor, admin.
//! Also the page used to approve a CLI sign-in code.

use leptos::prelude::Update;
use leptos::prelude::*;
use notekpr_core::protocol::*;

use crate::state::{self, Modal, Route, step, ui};
use crate::views::dialogs::NeedsServer;
use crate::views::icons::Icon;
use crate::views::width::WidthSlider;
use crate::{actions, api, views::avatar};
use crate::{ask, util};

#[component]
pub fn Settings(tab: String) -> impl IntoView {
    let ui = ui();
    let is_admin = ui.user.get_untracked().is_some_and(|u| u.is_admin);
    let tabs: Vec<(&str, &str, &str)> = {
        let mut t = vec![
            ("account", "Account", "users"),
            ("devices", "Devices", "device"),
            ("sessions", "Sessions", "key"),
            ("security", "Recovery", "shield"),
            ("agents", "AI agents", "bot"),
            ("editor", "Editor", "edit"),
        ];
        if crate::desktop::is_desktop() {
            t.insert(1, ("app", "Desktop app", "device"));
        }
        // Notes only on this computer: no sessions to see or end.
        if crate::desktop::this_computer() {
            t.retain(|(id, _, _)| *id != "sessions");
        }
        if is_admin {
            t.push(("admin", "Administration", "settings"));
        }
        t
    };
    let current = tab.clone();
    view! {
        <div class="page">
            <header class="page-head">
                <button class="icon-btn mobile-only" title="Menu" aria-label="Menu" on:click=move |_| ui.sidebar.set(true)><Icon name="menu"/></button>
                <div class="head-row">
                <h1 class="grow">"Settings"</h1>
                </div>
            </header>
            <div class="settings">
                <nav class="settings-nav">
                    {tabs.into_iter().map(|(id, label, icon)| {
                        let active = current == id;
                        view! { <button class:active=active on:click=move |_| state::navigate(Route::Settings(id.to_string()))><Icon name=icon/>" "{label}</button> }
                    }).collect_view()}
                </nav>
                <section class="settings-body">
                    {match tab.as_str() {
                        "devices" if crate::desktop::this_computer() => view! {
                            <h3>"Devices"</h3>
                            <NeedsServer what="Opening your notes on your other devices"/>
                        }.into_any(),
                        "agents" if crate::desktop::this_computer() => view! {
                            <h3>"AI agents"</h3>
                            <NeedsServer what="Giving AI agents vaults of their own">
                                <p class="muted small">"Here, an AI assistant can work with your notes through the Markdown folder (Settings → Desktop app)."</p>
                            </NeedsServer>
                        }.into_any(),
                        "devices" => view! { <Devices/> }.into_any(),
                        "sessions" => view! { <Sessions/> }.into_any(),
                        "security" => view! { <Security/> }.into_any(),
                        "agents" => view! { <Agents/> }.into_any(),
                        "editor" => view! { <EditorPrefs/> }.into_any(),
                        "app" if crate::desktop::is_desktop() => view! { <DesktopApp/> }.into_any(),
                        "admin" => view! { <Admin/> }.into_any(),
                        _ => view! { <Account/> }.into_any(),
                    }}
                </section>
            </div>
        </div>
    }
}

#[component]
fn Account() -> impl IntoView {
    let here = crate::desktop::here();
    let ui = ui();
    let u = ui.user.get_untracked();
    // What an export leaves out (everything goes, unless unticked).
    let skipped = RwSignal::new(std::collections::BTreeSet::<String>::new());
    let quick_notes = RwSignal::new(true);
    let has_quick = move || {
        ui.vaults.track();
        step(|c| c.quick_notes().is_some())
    };
    let busy = RwSignal::new(false);
    let chosen = move || {
        let s = skipped.get();
        ui.vaults
            .get()
            .into_iter()
            .filter(|v| v.loaded && !s.contains(&v.id))
            .map(|v| v.id)
            .collect::<Vec<_>>()
    };
    let export = move |_| {
        let (vaults, quick) = (chosen(), quick_notes.get_untracked() && has_quick());
        busy.set(true);
        leptos::task::spawn_local(async move {
            actions::export_account(vaults, quick).await;
            busy.set(false);
        });
    };
    let import = move |_| {
        actions::pick_files(false, ".zip", move |files| {
            busy.set(true);
            leptos::task::spawn_local(async move {
                let items = actions::files_to_import(files).await;
                actions::import_account(items).await;
                busy.set(false);
            });
        });
    };
    let fp = step(|c| c.account.as_ref().map(|a| a.public().fingerprint())).unwrap_or_default();
    // Asked afresh: the server may have been updated since this page loaded.
    let server_version = RwSignal::new(None::<String>);
    leptos::task::spawn_local(async move {
        if let Ok(i) = api::get::<ServerInfo>("/info").await {
            server_version.set(Some(i.version));
        }
    });
    let versions = move || {
        let app = notekpr_core::VERSION;
        match server_version.get() {
            None => format!("This app: {app}"),
            Some(s) if s == app => format!("This app: {app} · the server: {s}"),
            // The desktop app's files are its own: Desktop app → Version
            // says when a newer release is out.
            Some(s) if crate::desktop::is_desktop() => format!("This app: {app} · the server: {s}"),
            Some(s) => format!(
                "This app: {app} · the server: {s} — reload the page to use the server's version"
            ),
        }
    };
    view! {
        {u.map(|u| view! {
            <div class="person big">
                {avatar(&u.display_name, &u.id)}
                <div>
                    <div class="h">{u.display_name.clone()}</div>
                    <div class="muted">{u.email.clone().unwrap_or_default()}</div>
                    <div class="muted small">{format!("Member since {}", util::absolute_time(u.created_at))}</div>
                </div>
            </div>
            <p class="muted small">"Your name and e-mail come from your sign-in provider."</p>
        })}
        {move || super::account_page().map(|p| {
            // Where it goes, always: the text is the server's.
            let host = notekpr_core::protocol::account_page_host(&p.url).unwrap_or_default().to_string();
            let said = if p.label.contains(&host) {
                " — outside this app".to_string()
            } else {
                format!(" — at {host}, outside this app")
            };
            view! {
                <p class="account-page-line">
                    <a class="btn account-page" href=p.url.clone() title=p.url target="_blank" rel="noopener noreferrer"><Icon name="users"/>{format!(" {} ↗", p.label)}</a>
                    <span class="muted small account-page-host">{said}</span>
                </p>
            }
        })}
        <h3>"Your key fingerprint"</h3>
        <p class="fp big">{fp}</p>
        <p class="muted small">"When someone shares a vault with you, they can compare this fingerprint with what their screen shows to make sure nobody is in the middle."</p>
        <h3>"Data"</h3>
        <p class="muted small">"Export your notes as plain Markdown files in one .zip: the vaults you choose (their drawings too) and your Personal storage — your quick notes and saved shapes —, with their folders and attachments. Your data is never locked into a proprietary format."</p>
        <div class="export-choice">
            {move || has_quick().then(|| view! {
                <label class="check">
                    <input type="checkbox" class="export-quick" prop:checked=move || quick_notes.get()
                        on:change=move |ev| quick_notes.set(event_target_checked(&ev))/>
                    <Icon name="zap"/>
                    <span class="grow ellipsis">"Personal storage (quick notes, saved shapes)"</span>
                </label>
            })}
            {move || ui.vaults.get().into_iter().map(|v| {
                let id = v.id.clone();
                let id2 = v.id.clone();
                let loaded = v.loaded;
                view! {
                    <label class="check" title=v.error.clone()>
                        <input type="checkbox" class="export-vault" disabled=!loaded
                            prop:checked=move || loaded && !skipped.with(|s| s.contains(&id))
                            on:change=move |ev| {
                                let on = event_target_checked(&ev);
                                skipped.update(|s| { if on { s.remove(&id2); } else { s.insert(id2.clone()); } });
                            }/>
                        {super::vault_icon(Some(&v))}
                        <span class="grow ellipsis">{v.name.clone()}</span>
                        {(v.role != Role::Owner).then(|| view! { <span class="pill" title="Shared with you: you get a copy of your own">"shared"</span> })}
                    </label>
                }
            }).collect_view()}
        </div>
        <div class="row">
            <button class="btn primary export-account"
                disabled=move || busy.get() || (chosen().is_empty() && !(quick_notes.get() && has_quick()))
                on:click=export><Icon name="download"/>" Export"</button>
            <button class="btn import-account" disabled=move || busy.get() on:click=import><Icon name="upload"/>" Import an export…"</button>
            <Show when=move || busy.get()><span class="spinner inline"></span></Show>
        </div>
        {if crate::desktop::this_computer() {
            view! { <p class="muted small">"Moving your notes to a notekpr server? Export here, choose the server under Settings → Desktop app, sign in there and import the .zip under Settings → Account. The vaults come back named as they were, with their folders, files and icons, and your quick notes and saved shapes join that account's — without history or comments: the server starts fresh. An export is also a copy of your notes to keep: they are only on this computer."</p> }.into_any()
        } else {
            view! { <p class="muted small">"Moving to another notekpr server? Export here, sign up there and import the .zip under Settings → Account. The vaults come back named as they were, with their folders, files and icons, and your quick notes and saved shapes join that account's — without history, comments or the people they were shared with: the new server starts fresh. Then delete your account here, if you like."</p> }.into_any()
        }}
        <div class="row">
            <button class="btn danger delete-account" on:click=move |_| ui.modal.set(Some(Modal::DeleteAccount))>"Delete my account…"</button>
        </div>
        // Notes only on this computer: nothing to sign out of — the app would
        // sign in again — and forgetting the computer would forget them.
        {(!crate::desktop::this_computer()).then(|| view! {
            <h3>{util::capitalize(here)}</h3>
            <p class="muted small">{format!("Signing out keeps {here} as one of your devices: it keeps its key and your unsent changes, so next time you only sign in and your notes open right away.")}</p>
            <p class="muted small">{format!("On a shared or borrowed computer, forget {here} instead: it signs out, removes this device from your account and deletes its key, unsent changes and local copy of your notes. Signing in here again then needs approval from another device or your recovery key.")}</p>
            <div class="row">
                <button class="btn" on:click=move |_| leptos::task::spawn_local(state::sign_out())><Icon name="logout"/>" Sign out"</button>
                <button class="btn danger" on:click=move |_| leptos::task::spawn_local(state::forget_browser())>{format!("Forget {here}")}</button>
            </div>
        })}
        <h3>"Version"</h3>
        // The notices of everyone else's code the app is made of
        // (scripts/licenses.py): a page of its own, which opens without
        // signing in. The desktop app opens no other windows: it goes there,
        // and the page's link comes back.
        <p class="muted small">
            <span class="app-version">{versions}</span>" · "
            <a class="licenses-link" href="/licenses.html" rel="noopener"
                target=(!crate::desktop::is_desktop()).then_some("_blank")>"Licences"</a>
        </p>
    }
}

#[component]
fn Devices() -> impl IntoView {
    let ui = ui();
    let list = RwSignal::new(Vec::<DeviceInfo>::new());
    let reload = move || {
        leptos::task::spawn_local(async move {
            if let Ok(d) = api::get::<Vec<DeviceInfo>>("/devices").await {
                list.set(d);
            }
        });
    };
    reload();
    Effect::new(move |_| {
        ui.pending_devices.get();
        reload();
    });
    // Devices without post-quantum keys yet (#77): until they open notekpr
    // again (or are removed), the account's keys are also sealed to them
    // the old way.
    let pq = step(|c| state::pq::takes_kem(c).unwrap_or(false));
    let not_upgraded =
        move |d: &DeviceInfo| pq && d.status == DeviceStatus::Active && d.kem_public.is_none();
    view! {
        <p class="muted">"Each device keeps its own key. Removing a device signs it out and deletes its copy of your account key on the server."</p>
        {move || list.get().iter().any(not_upgraded).then(|| view! {
            <p class="muted small">"Devices marked “not upgraded” haven't opened notekpr since it moved to post-quantum keys. Until they do — or you remove them — your keys are also kept for them the old way."</p>
        })}
        <div class="list">
            {move || list.get().into_iter().map(|d| {
                let d2 = d.clone();
                let id = d.id.clone();
                let id2 = d.id.clone();
                let name = d.name.clone();
                view! {
                    <div class="list-row">
                        <Icon name="device"/>
                        <div class="grow">
                            <div>{d.name.clone()}{d.current.then(|| view! { <span class="pill">"this device"</span> })}
                                {(d.status == DeviceStatus::Pending).then(|| view! { <span class="pill warn">"waiting for approval"</span> })}
                                {not_upgraded(&d).then(|| view! { <span class="pill warn" title="It hasn't opened notekpr since it moved to post-quantum keys">"not upgraded"</span> })}</div>
                            <div class="muted small">{format!("added {} · last seen {}", util::relative_time(d.created_at), d.last_seen_at.map(util::relative_time).unwrap_or_else(|| "never".into()))}</div>
                        </div>
                        {(d.status == DeviceStatus::Pending).then(|| view! {
                            <button class="btn small primary" on:click=move |_| ui.modal.set(Some(Modal::ApproveDevice(d2.clone())))>"Review"</button>
                        })}
                        <button class="btn small rename-device" on:click=move |_| {
                            let (id, name) = (id.clone(), name.clone());
                            leptos::task::spawn_local(async move {
                                let typed = ask::input("Rename this device")
                                    .label("Device name")
                                    .value(name)
                                    .required()
                                    .button("Rename")
                                    .await;
                                if let Some(n) = typed {
                                    let _ = api::patch::<_, ()>(&format!("/devices/{id}"), &RenameRequest { name: n }).await;
                                    reload();
                                }
                            });
                        }>"Rename"</button>
                        {d.current.then(|| view! {
                            <button class="btn small danger" on:click=move |_| leptos::task::spawn_local(state::forget_browser())>{format!("Forget {}", crate::desktop::here())}</button>
                        })}
                        <button class="btn small danger" class:hidden=d.current on:click=move |_| {
                            let id = id2.clone();
                            leptos::task::spawn_local(async move {
                                let asked = ask::confirm("Remove this device?")
                                    .text("It will be signed out and can't decrypt new data. If it was lost or stolen, also rotate the keys of your shared vaults.")
                                    .button("Remove")
                                    .danger();
                                if !asked.await {
                                    return;
                                }
                                match api::delete(&format!("/devices/{id}")).await {
                                    Ok(()) => state::success("Device removed."),
                                    Err(e) => state::error(e.message),
                                }
                                reload();
                            });
                        }>"Remove"</button>
                    </div>
                }
            }).collect_view()}
        </div>
        <OfflineSetting/>
        <h3>"Add the command-line client"</h3>
        <p class="muted small">"Install the notekpr command-line client and run " <code>{format!("notekpr login --server {}", crate::desktop::server().unwrap_or_else(|| util::window().location().origin().unwrap_or_default()))}</code>
            ". It will show a code to confirm here, then ask this device to approve it."</p>
        {crate::desktop::is_desktop().then(|| view! {
            <p class="muted small">"The desktop app does what most people need the command-line client for — the Markdown folder too. It's for scripts, AI agents (its gateway) and computers without a screen."</p>
        })}
    }
}

/// The desktop app's own settings ([`crate::desktop`]): the tray, starting
/// at login, the Markdown folder and the accounts.
#[component]
fn DesktopApp() -> impl IntoView {
    let ui = ui();
    let info = RwSignal::new(crate::desktop::info());
    let reload = move || {
        leptos::task::spawn_local(async move {
            if let Ok(i) = crate::desktop::refresh().await {
                info.set(Some(i));
            }
        });
    };
    let tray = move || info.get().is_some_and(|i| i.tray);
    let set = move |what: &'static str, on: bool| {
        leptos::task::spawn_local(async move {
            let r = match what {
                "tray" => crate::desktop::set_close_to_tray(on).await,
                _ => crate::desktop::set_autostart(on).await,
            };
            if let Err(e) = r {
                state::error(e);
            }
            reload();
        });
    };
    let chosen = Callback::new(|()| {
        state::success("Your notes are being written into the Markdown folder.")
    });
    let stop = move |_| {
        leptos::task::spawn_local(async move {
            match crate::desktop::folder_off().await {
                Ok(()) => state::info("The Markdown folder is no longer kept in sync."),
                Err(e) if e == "cancelled" => {}
                Err(e) => state::error(e),
            }
        });
    };
    let open = move |_| {
        leptos::task::spawn_local(async move {
            if let Err(e) = crate::desktop::reveal_folder().await {
                state::error(e);
            }
        });
    };
    let retry = move |_| {
        leptos::task::spawn_local(async move {
            if let Err(e) = crate::desktop::folder_retry().await {
                state::error(e);
            }
        });
    };
    use crate::desktop::FolderStatus;
    // Only the folder's own changes re-draw it (not, say, waiting for the
    // CLI, which its offer shows itself).
    let folder = Memo::new(move |_| ui.desktop.get().folder);
    view! {
        <h3>"In the background"</h3>
        <label class="check">
            <input type="checkbox" class="close-to-tray" prop:checked=move || info.get().is_some_and(|i| i.close_to_tray && i.tray)
                disabled=move || !tray()
                on:change=move |ev| set("tray", event_target_checked(&ev))/>
            " Close to the tray"
        </label>
        <p class="muted small">{move || if tray() {
            "Closing the window keeps notekpr running in the tray: it stays in sync and opens again at once. Quit from the tray's menu."
        } else {
            "This desktop shows no tray icons, so closing the window quits notekpr."
        }}</p>
        <label class="check">
            <input type="checkbox" class="autostart" prop:checked=move || info.get().is_some_and(|i| i.autostart)
                on:change=move |ev| set("autostart", event_target_checked(&ev))/>
            " Start notekpr when you log in"
        </label>
        <p class="muted small">"It starts in the tray, without a window, and keeps your notes and the Markdown folder in sync from the start."</p>

        <h3>"Markdown folder"</h3>
        <p class="muted small">"Keep your notes as a folder of ordinary Markdown files as well, synced both ways while notekpr runs: edit them with any editor — Obsidian, VS Code, Neovim — and changes reach everyone. Each vault is a folder in it."</p>
        {move || match folder.get() {
            FolderStatus::Off => view! {
                <super::desktop_setup::CliOffer done=chosen/>
                <super::desktop_setup::FolderChooser done=chosen/>
            }.into_any(),
            FolderStatus::Starting { dir } => view! {
                <p class="folder-status">{format!("Starting {dir}…")}</p>
            }.into_any(),
            FolderStatus::Syncing { dir, vaults } => view! {
                <p class="folder-status">{format!("Keeping {dir} in sync ({vaults} vault{}).", if vaults == 1 { "" } else { "s" })}</p>
                <div class="row">
                    <button class="btn" on:click=open><Icon name="folder"/>" Open the folder"</button>
                    <button class="btn danger stop-folder" on:click=stop>"Stop…"</button>
                </div>
            }.into_any(),
            FolderStatus::Stopped { dir, error } => view! {
                <div class="alert error">{format!("{dir} isn't kept in sync: {error}")}</div>
                <div class="row">
                    <button class="btn" on:click=retry>"Try again"</button>
                    <button class="btn danger stop-folder" on:click=stop>"Stop…"</button>
                </div>
            }.into_any(),
        }}

        <h3>"Accounts"</h3>
        <p class="muted small">"Each keeps its own sign-in, notes and Markdown folder: pick one to open it, and switching back finds it as it was."</p>
        <super::accounts::AccountsList/>
        <div class="row">
            <button class="btn add-account" on:click=move |_| ui.modal.set(Some(Modal::Accounts))><Icon name="plus"/>" Add an account…"</button>
        </div>
        <h3>"Setup"</h3>
        <p class="muted small">"What the app asked when this account first opened: the Markdown folder, the tray and starting at login."</p>
        <div class="row">
            <button class="btn setup-again" on:click=move |_| super::desktop_setup::again()>"Set it up again…"</button>
        </div>
        <h3>"Version"</h3>
        <p class="muted small">{move || info.get().map(|i| format!("notekpr desktop app {}", i.version))}</p>
        {move || ui.desktop.get().update.map(|u| view! {
            <p class="update-available">{format!("notekpr {} is out, and your server runs it. Install it the way you installed this app: the app doesn't update itself.", u.version)}</p>
            <div class="row">
                <button class="btn" on:click=|_| crate::desktop::update_help()><Icon name="download"/>" How to update"</button>
            </div>
        })}
    }
}

/// "Keep this browser (computer) usable offline" (see `state::offline`).
#[component]
fn OfflineSetting() -> impl IntoView {
    let (here, in_here) = (crate::desktop::here(), crate::desktop::in_here());
    let on = RwSignal::new(step(|c| state::offline_enabled(c)));
    let busy = RwSignal::new(false);
    let supported = state::offline_supported();
    let toggle = move |want: bool| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            if want
                && !ask::confirm(format!("Keep what's needed to decrypt your notes {in_here}?"))
                    .text(format!("Anyone with a copy of {here}'s data could then read your notes without the server, even after you remove this device. Only do this on your own computer with disk encryption."))
                    .button("Turn on offline use")
                    .await
            {
                on.set(false);
                busy.set(false);
                return;
            }
            if want {
                match state::enable_offline().await {
                    Ok(()) => state::success(format!(
                        "{} now works without the server.",
                        util::capitalize(here)
                    )),
                    Err(e) => {
                        on.set(false);
                        state::error(format!("Could not turn on offline use: {e}"));
                    }
                }
            } else {
                state::disable_offline().await;
                state::info(format!("The offline data was removed from {here}."));
            }
            busy.set(false);
        });
    };
    view! {
        <h3>"Use without the server"</h3>
        <label class="check">
            <input type="checkbox" class="offline-toggle" prop:checked=move || on.get() disabled=move || busy.get() || !supported
                on:change=move |ev| { let want = event_target_checked(&ev); on.set(want); toggle(want); }/>
            {format!(" Keep {here} usable offline")}
        </label>
        <p class="muted small">
            {format!("Opens and edits your notes from {here}'s copy when the server can't be reached; changes sync when it is back. ")}
            {format!("This keeps the keys to your notes {in_here}: anyone with a copy of its data could read them, even after you remove this device. Use it only on your own computer, with disk encryption.")}
        </p>
        {(!supported).then(|| view! { <p class="muted small">"Needs the app to be served over HTTPS."</p> })}
    }
}

#[component]
fn Sessions() -> impl IntoView {
    let list = RwSignal::new(Vec::<SessionEntry>::new());
    let reload = move || {
        leptos::task::spawn_local(async move {
            if let Ok(s) = api::get::<Vec<SessionEntry>>("/me/sessions").await {
                list.set(s);
            }
        });
    };
    reload();
    view! {
        <p class="muted">"Places where you are signed in."</p>
        <div class="list">
            {move || list.get().into_iter().map(|s| {
                let id = s.id.clone();
                view! {
                    <div class="list-row">
                        <Icon name="key"/>
                        <div class="grow">
                            <div>{s.client_name.clone().unwrap_or_else(|| s.kind.clone())}{s.current.then(|| view! { <span class="pill">"this session"</span> })}</div>
                            <div class="muted small">{format!("{} · started {} · active {}", s.kind, util::relative_time(s.created_at), s.last_used_at.map(util::relative_time).unwrap_or_else(|| "—".into()))}</div>
                        </div>
                        {(!s.current).then(|| view! {
                            <button class="btn small danger" on:click=move |_| {
                                let id = id.clone();
                                leptos::task::spawn_local(async move { let _ = api::delete(&format!("/me/sessions/{id}")).await; reload(); });
                            }>"Sign out"</button>
                        })}
                    </div>
                }
            }).collect_view()}
        </div>
    }
}

#[component]
fn Security() -> impl IntoView {
    let new_key = RwSignal::new(None::<String>);
    view! {
        <h3>"Recovery key"</h3>
        <p>"Your recovery key unlocks your notes on a new device if all your devices are lost. Create a new one if you think the old one was exposed — the old key stops working immediately."</p>
        {move || match new_key.get() {
            Some(k) => {
                let k2 = k.clone();
                view! {
                    <div class="recovery-key">{k.clone()}</div>
                    <div class="row">
                        <button class="btn" on:click=move |_| { util::copy_to_clipboard(&k2); state::success("Copied."); }><Icon name="copy"/>" Copy"</button>
                        <button class="btn" on:click=move |_| util::download("notekpr-recovery-key.txt", "text/plain", format!("notekpr recovery key\n\n{k}\n").as_bytes())><Icon name="download"/>" Download"</button>
                    </div>
                }.into_any()
            }
            None => view! {
                <button class="btn" on:click=move |_| {
                    leptos::task::spawn_local(async move {
                        let asked = ask::confirm("Create a new recovery key?")
                            .text("Your old recovery key will stop working.")
                            .button("Create a new key");
                        if !asked.await {
                            return;
                        }
                        let hybrid = match state::pq::published().await {
                            Ok(h) => h,
                            Err(e) => { state::error(e); return; }
                        };
                        let req = step(|c| c.account.as_ref().map(|a| notekpr_core::engine::rotate_recovery(a, &c.user_id, util::now_ms().max(0) as u64, hybrid)));
                        if let Some((rk, req)) = req {
                            match api::put::<_, ()>("/me/recovery", &req).await {
                                Ok(()) => new_key.set(Some(rk.to_display())),
                                Err(e) => state::error(e.message),
                            }
                        }
                    });
                }><Icon name="key"/>" Create a new recovery key"</button>
            }.into_any(),
        }}
        <h3>"How your notes are protected"</h3>
        <ul class="bullets small">
            <li>"Notes, file names, folders, attachments and history are encrypted on your devices (XChaCha20-Poly1305) before upload."</li>
            <li>"Every note has its own key, and each vault a key that wraps them, shared with members via public-key encryption (HPKE: post-quantum ML-KEM-1024 with P-384, or X25519 for apps not yet up to date). The server only stores encrypted copies."</li>
            <li>"Who belongs to a vault, and who gets a note's key, is signed by its owners (Ed25519, and post-quantum ML-DSA-87 once their apps are up to date), so the server can't add anyone on its own."</li>
            <li>"Signing in (OIDC) proves who you are, but never gives anyone your keys."</li>
            <li>"Removing a member gives the vault new keys, so they can't read anything written afterwards. Removing a device signs it out; if it was lost or stolen, also rotate the keys of your vaults (“Rotate encryption key” in each vault’s settings)."</li>
        </ul>
    }
}

#[component]
fn Agents() -> impl IntoView {
    let list = RwSignal::new(Vec::<AgentInfo>::new());
    let created = RwSignal::new(None::<CreatedCredential>);
    let name = RwSignal::new(String::new());
    let reload = move || {
        leptos::task::spawn_local(async move {
            if let Ok(a) = api::get::<Vec<AgentInfo>>("/agents").await {
                list.set(a);
            }
        });
    };
    reload();
    let origin = util::window().location().origin().unwrap_or_default();
    view! {
        <p>"An agent is a separate identity for an AI assistant or automation. It has its own keys and only sees the vaults you explicitly share with it (as viewer or editor), through the notekpr CLI, the local agent gateway or a Markdown folder it edits."</p>
        <form class="row" on:submit=move |ev| {
            ev.prevent_default();
            let n = name.get_untracked();
            if n.trim().is_empty() { return; }
            leptos::task::spawn_local(async move {
                match api::post::<_, CreateAgentResponse>("/agents", &CreateAgentRequest { name: n }).await {
                    Ok(r) => { created.set(Some(r.credential)); name.set(String::new()); reload(); }
                    Err(e) => state::error(e.message),
                }
            });
        }>
            <input class="input grow" placeholder="Agent name (e.g. Home assistant)" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))/>
            <button class="btn primary" type="submit"><Icon name="plus"/>" Create agent"</button>
        </form>
        {move || created.get().map(|c| {
            let origin = origin.clone();
            let setup = format!("echo '{}' > agent.secret && chmod 600 agent.secret\nnotekpr agent setup --server {} --client-id {} --client-secret-file agent.secret", c.client_secret, origin, c.client_id);
            let s2 = setup.clone();
            view! {
                <div class="alert">
                    <b>"Copy these credentials now — the secret is shown only once."</b>
                    <pre class="mono small">{setup}</pre>
                    <button class="btn small" on:click=move |_| { util::copy_to_clipboard(&s2); state::success("Copied."); }><Icon name="copy"/>" Copy"</button>
                    <p class="small">"After setup, the agent prints its key fingerprint. Then share a vault with it from the vault's Share dialog (search for its name) and check that the fingerprint matches."</p>
                </div>
            }
        })}
        <div class="list">
            {move || list.get().into_iter().map(|a| {
                let id = a.id.clone();
                let id2 = a.id.clone();
                let fp = a.account_key.as_ref().and_then(|k| k.verify().ok()).map(|p| p.fingerprint());
                view! {
                    <div class="list-row col">
                        <div class="row">
                            <Icon name="bot"/>
                            <div class="grow">
                                <div>{a.display_name.clone()}</div>
                                <div class="muted small">{match &fp { Some(f) => format!("key {f}"), None => "not set up yet — run `notekpr agent setup`".into() }}</div>
                            </div>
                            <button class="btn small" on:click=move |_| {
                                let id = id.clone();
                                leptos::task::spawn_local(async move {
                                    match api::post_empty::<CreatedCredential>(&format!("/agents/{id}/credentials")).await {
                                        Ok(c) => { created.set(Some(c)); reload(); }
                                        Err(e) => state::error(e.message),
                                    }
                                });
                            }>"New secret"</button>
                            <button class="btn small danger" on:click=move |_| {
                                let id = id2.clone();
                                leptos::task::spawn_local(async move {
                                    let asked = ask::confirm("Delete this agent?")
                                        .text("It loses access to every vault immediately.")
                                        .button("Delete agent")
                                        .danger();
                                    if asked.await {
                                        let _ = api::delete(&format!("/agents/{id}")).await;
                                        reload();
                                    }
                                });
                            }>"Delete"</button>
                        </div>
                        {a.credentials.iter().filter(|c| c.revoked_at.is_none()).map(|c| {
                            let (aid, cid) = (a.id.clone(), c.client_id.clone());
                            view! {
                                <div class="cred small">
                                    <code>{c.client_id.clone()}</code>
                                    <span class="muted">{format!("created {} · used {}", util::relative_time(c.created_at), c.last_used_at.map(util::relative_time).unwrap_or_else(|| "never".into()))}</span>
                                    <button class="btn tiny" on:click=move |_| {
                                        let (aid, cid) = (aid.clone(), cid.clone());
                                        leptos::task::spawn_local(async move { let _ = api::delete(&format!("/agents/{aid}/credentials/{cid}")).await; reload(); });
                                    }>"Revoke"</button>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }
            }).collect_view()}
        </div>
    }
}

#[component]
fn EditorPrefs() -> impl IntoView {
    let ui = ui();
    view! {
        <label class="check">
            <input type="checkbox" class="vim-toggle" prop:checked=move || ui.ui_prefs.get().vim on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.vim = on); }/>
            " Vim keybindings (Esc for normal mode, i to insert)"
        </label>
        <label class="check">
            <input type="checkbox" class="line-numbers-toggle" prop:checked=move || ui.ui_prefs.get().line_numbers on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.line_numbers = on); }/>
            " Line numbers"<span class="muted small">" — beside the text, one for each line of the Markdown"</span>
        </label>
        <label class="check sub-check" class:disabled=move || !ui.ui_prefs.get().line_numbers>
            <input type="checkbox" class="relative-numbers-toggle" prop:checked=move || ui.ui_prefs.get().relative_numbers
                prop:disabled=move || !ui.ui_prefs.get().line_numbers
                on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.relative_numbers = on); }/>
            " Relative"<span class="muted small">" — how far each line is from the caret's, as Vim's relativenumber (5j goes to the 5)"</span>
        </label>
        <label class="check">
            <input type="checkbox" class="code-numbers-toggle" prop:checked=move || ui.ui_prefs.get().code_numbers on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.code_numbers = on); }/>
            " Line numbers in code blocks"<span class="muted small">" — ln=false after a block's language hides them for that block"</span>
        </label>
        <label class="check">
            <input type="checkbox" class="code-guides-toggle" prop:checked=move || ui.ui_prefs.get().code_guides on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.code_guides = on); }/>
            " Indentation guides in code blocks"<span class="muted small">" — vl=false after a block's language hides them for that block"</span>
        </label>
        <label class="check">
            <input type="checkbox" class="code-wrap-toggle" prop:checked=move || ui.ui_prefs.get().code_wrap on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.code_wrap = on); }/>
            " Wrap long lines in code blocks"<span class="muted small">" — wrap=false or wrap=true after a block's language decides for that block"</span>
        </label>
        <label class="check">
            <input type="checkbox" prop:checked=move || ui.ui_prefs.get().right_panel on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.right_panel = on); }/>
            " Show backlinks & outline panel"
        </label>
        <h3>"Theme"</h3>
        <div class="seg">
            {["system", "light", "dark"].into_iter().map(|t| view! {
                <button class:on=move || ui.ui_prefs.get().theme == t on:click=move |_| state::set_ui_prefs(|p| p.theme = t.into())>{t}</button>
            }).collect_view()}
        </div>
        <NoteWidthPrefs/>
        <QuickNotesPrefs/>
        <MentionPrefs/>
    }
}

/// System notifications when someone mentions us (this browser, or in the
/// desktop app this computer).
#[component]
fn MentionPrefs() -> impl IntoView {
    let ui = ui();
    let supported = state::notifications_supported();
    let what = if crate::desktop::is_desktop() {
        " — a system notification while notekpr's window isn't in front, also while it is in the tray (the sidebar's @ lists mentions either way)"
    } else if supported {
        " — a system notification from this browser while notekpr is open but not in front (the sidebar's @ lists mentions either way)"
    } else {
        " — this browser can't show notifications"
    };
    view! {
        <h3>"Mentions"</h3>
        <label class="check">
            <input type="checkbox" class="mention-notify-toggle" disabled=!supported
                prop:checked=move || ui.ui_prefs.get().mention_notifications
                on:change=move |ev| {
                    let on = event_target_checked(&ev);
                    leptos::task::spawn_local(state::set_mention_notifications(on));
                }/>
            " Notify me when someone mentions me"
            <span class="muted small">{what}</span>
        </label>
    }
}

/// How wide notes are by default: in this browser, or on all devices (synced).
#[component]
fn NoteWidthPrefs() -> impl IntoView {
    let ui = ui();
    let shared = Memo::new(move |_| {
        ui.prefs_rev.get();
        step(|c| c.prefs.note_width.is_some())
    });
    let value = Memo::new(move |_| {
        ui.prefs_rev.get();
        let local = ui.ui_prefs.with(|p| p.note_width);
        step(|c| state::default_width(c, local))
    });
    view! {
        <h3>"Note width"</h3>
        <div class="width-prefs">
            <WidthSlider value=value.into() on_change=Callback::new(|w| step(|c| state::set_default_width(c, w)))/>
        </div>
        <label class="check">
            <input type="checkbox" class="width-shared" prop:checked=move || shared.get()
                on:change=move |ev| { let on = event_target_checked(&ev); step(|c| state::share_default_width(c, on)); }/>
            " The same on all my devices"<span class="muted small">{format!(" — otherwise just {}. A note's ⋯ menu gives it its own width, only for you.", crate::desktop::here())}</span>
        </label>
    }
}

/// Whether the sidebar shows the quick notes (this browser).
#[component]
fn QuickNotesPrefs() -> impl IntoView {
    let ui = ui();
    view! {
        <h3>"Quick notes"</h3>
        <label class="check">
            <input type="checkbox" class="quick-sidebar-toggle" prop:checked=move || ui.ui_prefs.get().quick_notes
                on:change=move |ev| { let on = event_target_checked(&ev); state::set_ui_prefs(|p| p.quick_notes = on); }/>
            " Show quick notes in the sidebar"
        </label>
        <p class="muted small">"Quick notes are yours alone, in no vault: move one to a vault to keep it. New one: Alt+Q."</p>
    }
}

#[component]
fn Admin() -> impl IntoView {
    let users = RwSignal::new(Vec::<AdminUser>::new());
    let stats = RwSignal::new(None::<AdminStats>);
    // The instance's defaults, once the settings arrived.
    let defaults = RwSignal::new(None::<InstanceSettings>);
    let editing = RwSignal::new(None::<String>);
    // Whose vaults the vault list shows (all: `None`).
    let vaults_of = RwSignal::new(None::<(String, String)>);
    // Only people the limits per person refused, or who were suspended,
    // lately (the most refused first).
    let limited = RwSignal::new(false);
    let reload = move || {
        leptos::task::spawn_local(async move {
            let path = if limited.get_untracked() {
                "/admin/users?limited=true"
            } else {
                "/admin/users"
            };
            if let Ok(u) = api::get(path).await {
                users.set(u);
            }
            if let Ok(s) = api::get("/admin/stats").await {
                stats.set(Some(s));
            }
        });
    };
    reload();
    let me = step(|c| c.user_id.clone());
    let patch_user = move |id: String, change: AdminUpdateUser| {
        leptos::task::spawn_local(async move {
            if let Err(e) =
                api::patch::<_, serde_json::Value>(&format!("/admin/users/{id}"), &change).await
            {
                state::error(e.message);
            }
            reload();
        });
    };
    view! {
        <p class="muted">"Administrators manage accounts. They cannot read anyone's notes or vault names."</p>
        {move || stats.get().map(|s| view! {
            <div class="stats">
                <div><b>{s.users}</b><span>"people"</span></div>
                <div><b>{s.agents}</b><span>"agents"</span></div>
                <div><b>{s.vaults}</b><span>"vaults"</span></div>
                <div><b>{s.objects}</b><span>"documents"</span></div>
                <div><b>{s.attachments}</b><span>"files"</span></div>
                <div><b>{util::human_bytes(s.storage_bytes as u64)}</b><span>"database"</span></div>
            </div>
            <p class="muted small server-version">{format!("Server version {}", s.version)}</p>
        })}
        <InstanceSettingsPanel defaults=defaults on_saved=Callback::new(move |()| reload())/>
        <h3>"Accounts"</h3>
        <label class="check limited-toggle">
            <input type="checkbox" prop:checked=move || limited.get()
                on:change=move |ev| { limited.set(event_target_checked(&ev)); reload(); }/>
            <span>"Limited"</span>
            <span class="muted small">" — only people the limits per person turned away, or who were suspended, in the last 24 hours: the most turned away first"</span>
        </label>
        <div class="list scroll admin-users">
            {move || users.get().into_iter().map(|u| {
                let id = u.id.clone();
                let id2 = u.id.clone();
                let id3 = u.id.clone();
                let is_me = u.id == me;
                let disabled = u.disabled;
                let admin = u.is_admin;
                let person = u.kind == PrincipalKind::Human;
                let open = {
                    let id = u.id.clone();
                    move || editing.get().as_deref() == Some(id.as_str())
                };
                let (owned, agent_count, va, aa) = (u.owned_vault_count, u.agent_count, u.vault_allowance, u.agent_allowance);
                let (quick_count, qa) = (u.quick_note_count, u.quick_note_allowance);
                let (quick_stored, qsa) = (u.quick_notes_storage_bytes, u.quick_notes_storage_allowance);
                let stored = util::human_bytes(u.storage_bytes);
                let suspended = u.suspended_until;
                let refused = u.refused;
                let id4 = u.id.clone();
                let usage = move || person.then(|| {
                    let d = defaults.get();
                    format!(
                        "owns {} · {} · {}, their Personal storage taking {} · their vaults take {stored}",
                        allowance_usage(owned, va, d.as_ref().map(|d| d.vaults_per_user), "vault"),
                        allowance_usage(agent_count, aa, d.as_ref().map(|d| d.agents_per_user), "agent"),
                        allowance_usage(quick_count, qa, d.as_ref().map(|d| d.quick_notes_per_user), "quick note"),
                        storage_usage(quick_stored, qsa, d.as_ref().map(|d| d.quick_notes_storage_mb)),
                    )
                });
                let whose = (u.id.clone(), u.display_name.clone());
                let (vaults, agents) = (RwSignal::new(u.vault_allowance), RwSignal::new(u.agent_allowance));
                let quick_notes = RwSignal::new(u.quick_note_allowance);
                let quick_notes_storage = RwSignal::new(qsa);
                let (rate, writes) = (RwSignal::new(u.rate_allowance), RwSignal::new(u.write_allowance));
                let quick_notes_full = move || person && {
                    let d = defaults.get();
                    qsa.resolve(d.map(|d| d.quick_notes_storage_mb).unwrap_or_default())
                        .reached_mb(quick_stored)
                };
                view! {
                    <div class="list-row col" class:dim=disabled data-user=u.display_name.clone()>
                        <div class="row">
                            {avatar(&u.display_name, &u.id)}
                            <div class="grow">
                                <div>{u.display_name.clone()}{admin.then(|| view! { <span class="pill">"admin"</span> })}
                                    {(u.kind == PrincipalKind::Agent).then(|| view! { <span class="tag-agent">"agent"</span> })}
                                    {disabled.then(|| view! { <span class="pill warn">"disabled"</span> })}
                                    {suspended.map(|t| view! { <span class="pill warn suspended">{format!("suspended until {}", util::about_when(t))}</span> })}
                                    {move || quick_notes_full().then(|| view! { <span class="pill warn">"Personal storage full"</span> })}</div>
                                <div class="muted small">{format!("{} · {} vaults · {} devices · last login {}", u.email.clone().unwrap_or_default(), u.vault_count, u.device_count, u.last_login_at.map(util::relative_time).unwrap_or_else(|| "never".into()))}</div>
                                {person.then(|| view! { <div class="muted small allowance-usage">{usage}</div> })}
                                {refused.any().then(|| {
                                    let mut what = Vec::new();
                                    if refused.requests > 0 {
                                        what.push(format!("{} by their rate", util::count(refused.requests as usize, "request", "requests")));
                                    }
                                    if refused.writes > 0 {
                                        what.push(format!("{} by their daily allowance", util::count(refused.writes as usize, "change", "changes")));
                                    }
                                    view! { <div class="muted small refused">{format!("turned away in the last 24 hours: {}", what.join(", "))}</div> }
                                })}
                            </div>
                            <div class="row-actions">
                                {person.then(|| {
                                    let id = id3.clone();
                                    let whose = whose.clone();
                                    view! {
                                        <button class="btn small their-vaults-btn" title="Their vaults, in the list below"
                                            on:click=move |_| {
                                                vaults_of.set(Some(whose.clone()));
                                                if let Some(list) = util::window().document().and_then(|d| d.query_selector(".admin-vaults-title").ok().flatten()) {
                                                    list.scroll_into_view();
                                                }
                                            }>"Vaults"</button>
                                        <button class="btn small limits-btn" on:click=move |ev| {
                                            editing.update(|e| {
                                                *e = if e.as_deref() == Some(id.as_str()) { None } else { Some(id.clone()) };
                                            });
                                            reveal_row(&ev);
                                        }>"Limits"</button>
                                    }
                                })}
                                {(!is_me && person).then(|| view! {
                                    <button class="btn small" on:click=move |_| patch_user(id.clone(), AdminUpdateUser { is_admin: Some(!admin), ..Default::default() })>
                                        {if admin { "Remove admin" } else { "Make admin" }}</button>
                                })}
                                {(!is_me && person).then(|| view! {
                                    <button class="btn small suspend-btn" title=move || if suspended.is_some() { "Let them in again now" } else { "Refuse everything they and their agents ask for a day" }
                                        on:click=move |_| patch_user(id4.clone(), AdminUpdateUser {
                                            suspended_until: Some(if suspended.is_some() { 0 } else { util::now_ms() + 24 * 3600 * 1000 }),
                                            ..Default::default()
                                        })>
                                        {if suspended.is_some() { "Lift suspension" } else { "Suspend for a day" }}</button>
                                })}
                                {(!is_me).then(|| view! {
                                    <button class="btn small danger" on:click=move |_| patch_user(id2.clone(), AdminUpdateUser { disabled: Some(!disabled), ..Default::default() })>
                                        {if disabled { "Enable" } else { "Disable" }}</button>
                                })}
                            </div>
                        </div>
                        {move || open().then(|| {
                            let id = u.id.clone();
                            let d = defaults.get_untracked();
                            view! {
                                <div class="allowances">
                                    <AllowanceField label="Vaults they may own" value=vaults default=d.as_ref().map(|d| d.vaults_per_user) class="vault-allowance"/>
                                    <AllowanceField label="Agents they may have" value=agents default=d.as_ref().map(|d| d.agents_per_user) class="agent-allowance"/>
                                    <AllowanceField label="Quick notes they may keep" value=quick_notes default=d.as_ref().map(|d| d.quick_notes_per_user) class="quick-note-allowance"/>
                                    <AllowanceField label="Personal storage (MiB)" value=quick_notes_storage default=d.as_ref().map(|d| d.quick_notes_storage_mb) class="quick-notes-storage-allowance"/>
                                    <AllowanceField label="Requests per second" value=rate default=d.as_ref().map(|d| Limit::Max(u64::from(d.person_rate_limit_rps))) class="rate-allowance"/>
                                    <AllowanceField label="Changes a day (MiB)" value=writes default=d.as_ref().map(|d| d.writes_per_day_mb) class="write-allowance"/>
                                    <div class="row">
                                        <button class="btn small primary save-allowances" on:click=move |_| {
                                            editing.set(None);
                                            patch_user(id.clone(), AdminUpdateUser {
                                                vault_allowance: Some(vaults.get_untracked()),
                                                agent_allowance: Some(agents.get_untracked()),
                                                quick_note_allowance: Some(quick_notes.get_untracked()),
                                                quick_notes_storage_allowance: Some(quick_notes_storage.get_untracked()),
                                                rate_allowance: Some(rate.get_untracked()),
                                                write_allowance: Some(writes.get_untracked()),
                                                ..Default::default()
                                            });
                                        }>"Save"</button>
                                        <span class="muted small">"Shared vaults don't count. Nothing they have is removed when you lower a limit."</span>
                                    </div>
                                </div>
                            }
                        })}
                    </div>
                }
            }).collect_view()}
        </div>
        <AdminVaults defaults=defaults owner=vaults_of on_saved=Callback::new(move |()| reload())/>
        <AdminClients/>
    }
}

/// Vaults by size, the largest first: their id, owner and size — never a
/// name or anything in them. People read a vault's id in its settings and
/// give it to ask for more room; *Limit* gives a vault a limit of its own.
#[component]
fn AdminVaults(
    defaults: RwSignal<Option<InstanceSettings>>,
    owner: RwSignal<Option<(String, String)>>,
    on_saved: Callback<()>,
) -> impl IntoView {
    let list = RwSignal::new(Vec::<AdminVault>::new());
    let search = RwSignal::new(String::new());
    let editing = RwSignal::new(None::<String>);
    // Only the latest search's answer is shown: an earlier one may arrive last.
    let latest = StoredValue::new(0u64);
    let load = move || {
        let id = search.get_untracked().trim().to_string();
        let whose = owner.get_untracked().map(|(id, _)| id);
        let n = latest.get_value() + 1;
        latest.set_value(n);
        leptos::task::spawn_local(async move {
            let mut query = Vec::new();
            if !id.is_empty() {
                query.push(format!("id={}", api::q(&id)));
            }
            if let Some(o) = whose {
                query.push(format!("owner={}", api::q(&o)));
            }
            let path = match query.is_empty() {
                true => "/admin/vaults".to_string(),
                false => format!("/admin/vaults?{}", query.join("&")),
            };
            match api::get::<Vec<AdminVault>>(&path).await {
                Ok(l) if latest.get_value() == n => list.set(l),
                Ok(_) => {}
                Err(e) => state::error(e.message),
            }
        });
    };
    // Again whenever the owner filter changes.
    Effect::new(move |_| {
        owner.track();
        load();
    });
    let save = move |id: String, storage: Allowance, drawings: Allowance| {
        leptos::task::spawn_local(async move {
            let change = AdminUpdateVault {
                storage_allowance: Some(storage),
                drawing_allowance: Some(drawings),
            };
            match api::patch::<_, serde_json::Value>(&format!("/admin/vaults/{id}"), &change).await
            {
                Ok(_) => {
                    state::success("Vault limit saved.");
                    on_saved.run(());
                }
                Err(e) => state::error(e.message),
            }
            load();
        });
    };
    view! {
        <h3 class="admin-vaults-title">"Vaults"</h3>
        <p class="muted small">"The largest first. You see a vault's id, owner, size and how many drawings it holds — never its name or what's in it. Its members find the id in its settings, to ask you for more room. Someone's Personal storage (quick notes, saved shapes) isn't listed: its limit is the person's (Accounts → Limits)."</p>
        <form class="row vault-search" on:submit=move |ev| { ev.prevent_default(); load(); }>
            <input class="input grow vault-search-id" placeholder="A vault's id"
                prop:value=move || search.get() on:input=move |ev| search.set(event_target_value(&ev))/>
            <button class="btn" type="submit">"Find"</button>
            {move || (!search.get().is_empty()).then(|| view! {
                <button class="btn ghost" type="button" on:click=move |_| { search.set(String::new()); load(); }>"All"</button>
            })}
        </form>
        {move || owner.get().map(|(_, name)| view! {
            <p class="vaults-of small">{format!("{name}'s vaults ")}
                <button class="btn small ghost" on:click=move |_| owner.set(None)>"Show all"</button></p>
        })}
        <div class="list scroll admin-vaults">
            {move || {
                let d = defaults.get();
                let rows = list.get();
                if rows.is_empty() {
                    return view! { <p class="muted small">"No vault found."</p> }.into_any();
                }
                rows.into_iter().map(|a| {
                    let limit = a.storage_allowance.resolve(d.as_ref().map(|d| d.storage_per_vault_mb).unwrap_or_default());
                    let used = util::human_bytes(a.storage_bytes);
                    let usage = match limit.max() {
                        Some(mb) => format!("{used} of {}", util::human_bytes(mb.saturating_mul(MIB))),
                        None => format!("{used} (no limit)"),
                    };
                    let full = limit.reached_mb(a.storage_bytes);
                    let own = if a.storage_allowance == Allowance::Default { "" } else { " · its own limit" };
                    let drawings = notekpr_core::drawings::count_text(
                        a.drawing_count,
                        a.drawing_allowance.resolve(d.as_ref().map(|d| d.drawings_per_vault).unwrap_or_default()),
                    );
                    let value = RwSignal::new(a.storage_allowance);
                    let drawing_value = RwSignal::new(a.drawing_allowance);
                    let open = {
                        let id = a.id.clone();
                        move || editing.get().as_deref() == Some(id.as_str())
                    };
                    let (id, id2) = (a.id.clone(), a.id.clone());
                    view! {
                        <div class="list-row col" data-vault=a.id.clone()>
                            <div class="row">
                                {avatar(&a.owner_name, &a.owner_id)}
                                <div class="grow">
                                    <div><code class="vault-id">{a.id.clone()}</code>
                                        {full.then(|| view! { <span class="pill warn">"full"</span> })}</div>
                                    <div class="muted small vault-usage">{format!("{} · {usage}{own} · {drawings}", a.owner_name)}</div>
                                </div>
                                <button class="btn small vault-limit-btn" on:click=move |ev| {
                                    editing.update(|e| {
                                        *e = if e.as_deref() == Some(id.as_str()) { None } else { Some(id.clone()) };
                                    });
                                    reveal_row(&ev);
                                }>"Limit"</button>
                            </div>
                            {move || open().then(|| {
                                let id = id2.clone();
                                let d = defaults.get_untracked();
                                view! {
                                    <div class="allowances">
                                        <AllowanceField label="Storage (MiB)" value=value default=d.as_ref().map(|d| d.storage_per_vault_mb) class="storage-allowance"/>
                                        <AllowanceField label="Drawings it may hold" value=drawing_value default=d.as_ref().map(|d| d.drawings_per_vault) class="vault-drawing-allowance"/>
                                        <div class="row">
                                            <button class="btn small primary save-vault-limit" on:click=move |_| {
                                                editing.set(None);
                                                save(id.clone(), value.get_untracked(), drawing_value.get_untracked());
                                            }>"Save"</button>
                                            <span class="muted small">"At its storage limit a vault takes no new content until something in it is deleted for good; at its drawings limit, no new drawing. Nothing is removed when you lower them."</span>
                                        </div>
                                    </div>
                                }
                            })}
                        </div>
                    }
                }).collect_view().into_any()
            }}
        </div>
    }
}

/// Keep the row whose button was clicked in sight once it has opened, in a
/// list that scrolls (`.list.scroll`).
fn reveal_row(ev: &web_sys::MouseEvent) {
    use wasm_bindgen::JsCast;
    let row = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .and_then(|e| e.closest(".list-row").ok().flatten());
    if let Some(row) = row {
        request_animation_frame(move || {
            let opts = web_sys::ScrollIntoViewOptions::new();
            opts.set_block(web_sys::ScrollLogicalPosition::Nearest);
            row.scroll_into_view_with_scroll_into_view_options(&opts);
        });
    }
}

/// Admin clients: scripts and services (a billing system, say) that use the
/// admin API with tokens of their own, limited to their scopes.
#[component]
fn AdminClients() -> impl IntoView {
    let list = RwSignal::new(Vec::<AdminClientInfo>::new());
    let created = RwSignal::new(None::<CreatedAdminToken>);
    let name = RwSignal::new(String::new());
    let chosen = RwSignal::new(vec![AdminScope::Accounts]);
    let reload = move || {
        leptos::task::spawn_local(async move {
            if let Ok(c) = api::get::<Vec<AdminClientInfo>>("/admin/clients").await {
                list.set(c);
            }
        });
    };
    reload();
    let shown = move |r: api::Result<CreatedAdminToken>| match r {
        Ok(t) => {
            created.set(Some(t));
            reload();
        }
        Err(e) => state::error(e.message),
    };
    let scope_text = |s: AdminScope| match s {
        AdminScope::Read => "read: accounts, statistics, settings, admin clients",
        AdminScope::Settings => {
            "settings: instance settings — limits, sizes, read-only mode and more"
        }
        AdminScope::Accounts => "accounts: disable, enable, limits per person and per vault",
        AdminScope::Admins => "admins: give and take the admin role",
        AdminScope::Clients => {
            "clients: manage admin clients (never with more than its own scopes)"
        }
    };
    view! {
        <h3>"Admin clients"</h3>
        <p class="muted small">"Scripts and services that administer this server through the admin API — a billing system setting limits, say. Each has its own name, scopes and tokens (rotate them by adding a new one, then revoking the old); none can read anything in a vault."</p>
        <form class="admin-client-new" on:submit=move |ev| {
            ev.prevent_default();
            let req = CreateAdminClient { name: name.get_untracked().trim().to_string(), scopes: chosen.get_untracked() };
            if req.name.is_empty() { return; }
            leptos::task::spawn_local(async move {
                let r = api::post::<_, CreatedAdminToken>("/admin/clients", &req).await;
                if r.is_ok() { name.set(String::new()); }
                shown(r);
            });
        }>
            <div class="row">
                <input class="input grow client-name" placeholder="Name (e.g. billing)" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))/>
                <button class="btn primary create-client" type="submit"><Icon name="plus"/>" Create admin client"</button>
            </div>
            <div class="scopes">
                {AdminScope::ALL.into_iter().map(|s| {
                    let fixed = s == AdminScope::Read;
                    view! {
                        <label class="check">
                            <input type="checkbox" class=format!("scope-{}", s.as_str())
                                disabled=fixed
                                prop:checked=move || fixed || chosen.with(|c| c.contains(&s))
                                on:change=move |ev| {
                                    let on = event_target_checked(&ev);
                                    chosen.update(|c| { c.retain(|x| *x != s); if on { c.push(s); } });
                                }/>
                            <span class="small">{scope_text(s)}</span>
                        </label>
                    }
                }).collect_view()}
            </div>
        </form>
        {move || created.get().map(|t| {
            let token = t.token.clone();
            view! {
                <div class="alert new-admin-token">
                    <b>{format!("The token of “{}” — copy it now, it is shown only once.", t.client.name)}</b>
                    <pre class="mono small">{t.token.clone()}</pre>
                    <div class="row">
                        <button class="btn small" on:click=move |_| { util::copy_to_clipboard(&token); state::success("Copied."); }><Icon name="copy"/>" Copy"</button>
                        <button class="btn small ghost" on:click=move |_| created.set(None)>"Done"</button>
                    </div>
                    <p class="small muted">"Send it as Authorization: Bearer <token> to /api/v1/admin/…"</p>
                </div>
            }
        })}
        <div class="list admin-clients">
            {move || list.get().into_iter().map(|c| {
                let (id, id2) = (c.id.clone(), c.id.clone());
                let name = c.name.clone();
                let scopes = c.scopes.iter().filter(|s| **s != AdminScope::Read).map(|s| s.as_str()).collect::<Vec<_>>();
                view! {
                    <div class="list-row col" data-client=c.name.clone()>
                        <div class="row">
                            <Icon name="key"/>
                            <div class="grow">
                                <div>{c.name.clone()}{c.managed.then(|| view! { <span class="pill" title="Its scopes and tokens come from the server's configuration (notekpr-server admin-client ensure), which puts them back whenever it runs">"managed"</span> })}</div>
                                <div class="muted small">{if scopes.is_empty() { "read only".to_string() } else { format!("read, {}", scopes.join(", ")) }}{format!(" · created {}", util::relative_time(c.created_at))}</div>
                            </div>
                            <button class="btn small new-token" on:click=move |_| {
                                let id = id.clone();
                                leptos::task::spawn_local(async move { shown(api::post_empty::<CreatedAdminToken>(&format!("/admin/clients/{id}/tokens")).await) });
                            }>"New token"</button>
                            <button class="btn small danger delete-client" on:click=move |_| {
                                let id = id2.clone();
                                let asked = ask::confirm(format!("Delete the admin client “{name}”?"))
                                    .text("Its tokens stop working immediately.")
                                    .button("Delete client")
                                    .danger();
                                leptos::task::spawn_local(async move {
                                    if !asked.await {
                                        return;
                                    }
                                    if let Err(e) = api::delete(&format!("/admin/clients/{id}")).await { state::error(e.message); }
                                    reload();
                                });
                            }>"Delete"</button>
                        </div>
                        {c.tokens.iter().map(|t| {
                            let (cid, tid) = (c.id.clone(), t.id.clone());
                            view! {
                                <div class="cred small">
                                    <code>{t.hint.clone()}</code>
                                    <span class="muted">{format!("created {} · used {}", util::relative_time(t.created_at), t.last_used_at.map(util::relative_time).unwrap_or_else(|| "never".into()))}</span>
                                    <button class="btn tiny revoke-token" on:click=move |_| {
                                        let (cid, tid) = (cid.clone(), tid.clone());
                                        leptos::task::spawn_local(async move {
                                            if let Err(e) = api::delete(&format!("/admin/clients/{cid}/tokens/{tid}")).await { state::error(e.message); }
                                            reload();
                                        });
                                    }>"Revoke"</button>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }
            }).collect_view()}
        </div>
    }
}

/// "2 of 3 vaults", "1 agent (no limit)".
fn allowance_usage(n: i64, a: Allowance, default: Option<Limit>, what: &str) -> String {
    let things = if n == 1 {
        what.to_string()
    } else {
        format!("{what}s")
    };
    let limit = match a {
        Allowance::Default => default,
        a => Some(a.resolve(Limit::Unlimited)),
    };
    match limit {
        Some(Limit::Max(m)) => format!("{n} of {m} {what}s"),
        Some(Limit::Unlimited) => format!("{n} {things} (no limit)"),
        None => format!("{n} {things}"),
    }
}

/// What something takes of its storage limit (MiB): its own allowance, else
/// `default` (unknown until the settings arrived).
fn storage_usage(bytes: u64, a: Allowance, default: Option<Limit>) -> String {
    let used = util::human_bytes(bytes);
    let limit = match a {
        Allowance::Default => default,
        a => Some(a.resolve(Limit::Unlimited)),
    };
    match limit.and_then(|l| l.max()) {
        Some(mb) => format!("{used} of {}", util::human_bytes(mb.saturating_mul(MIB))),
        None => used,
    }
}

/// The instance settings (limits, read-only mode, sizes, lifetimes, …).
#[component]
fn InstanceSettingsPanel(
    defaults: RwSignal<Option<InstanceSettings>>,
    on_saved: Callback<()>,
) -> impl IntoView {
    let status = RwSignal::new(None::<AdminSettings>);
    let s = InstanceSettings::default();
    let fields = (
        RwSignal::new(s.max_users),
        RwSignal::new(s.max_agents),
        RwSignal::new(s.max_vaults),
        RwSignal::new(s.vaults_per_user),
        RwSignal::new(s.agents_per_user),
        RwSignal::new(s.quick_notes_per_user),
        RwSignal::new(s.max_storage_mb),
        RwSignal::new(s.storage_per_vault_mb),
        RwSignal::new(s.quick_notes_storage_mb),
        RwSignal::new(s.drawings_per_vault),
    );
    let invitations_pending = RwSignal::new(s.invitations_pending);
    let invitations_per_day = RwSignal::new(s.invitations_per_day);
    let writes_per_day = RwSignal::new(s.writes_per_day_mb);
    let (
        users,
        agents,
        vaults,
        vaults_per_user,
        agents_per_user,
        quick_per_user,
        storage,
        per_vault,
        quick_notes_storage,
        drawings_per_vault,
    ) = fields;
    let oldest_app = RwSignal::new(String::new());
    let (account_url, account_label) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    // The server's sizes, history, deleting, rate limits, sign-ins: edited
    // here, saved together.
    let server = RwSignal::new(InstanceSettings::default());
    let show = move |a: AdminSettings| {
        let s = &a.settings;
        oldest_app.set(s.oldest_app_version.clone());
        account_url.set(s.account_page_url.clone());
        account_label.set(s.account_page_label.clone());
        server.set(s.clone());
        users.set(s.max_users);
        agents.set(s.max_agents);
        vaults.set(s.max_vaults);
        vaults_per_user.set(s.vaults_per_user);
        agents_per_user.set(s.agents_per_user);
        quick_per_user.set(s.quick_notes_per_user);
        storage.set(s.max_storage_mb);
        per_vault.set(s.storage_per_vault_mb);
        quick_notes_storage.set(s.quick_notes_storage_mb);
        drawings_per_vault.set(s.drawings_per_vault);
        invitations_pending.set(s.invitations_pending);
        invitations_per_day.set(s.invitations_per_day);
        writes_per_day.set(s.writes_per_day_mb);
        defaults.set(Some(a.settings.clone()));
        status.set(Some(a));
    };
    leptos::task::spawn_local(async move {
        if let Ok(a) = api::get::<AdminSettings>("/admin/settings").await {
            show(a);
        }
    });
    let save = move |change: InstanceSettingsUpdate| {
        leptos::task::spawn_local(async move {
            match api::patch::<_, AdminSettings>("/admin/settings", &change).await {
                Ok(a) => {
                    show(a);
                    state::success("Instance settings saved.");
                    on_saved.run(());
                    // This app follows new sizes at once (others when they
                    // next ask the server).
                    if let Ok(i) = api::get::<ServerInfo>("/info").await {
                        ui().server.set(Some(i));
                    }
                }
                Err(e) => state::error(e.message),
            }
        });
    };
    // The fields are made once the settings arrived (they start from them).
    let loaded = Memo::new(move |_| status.with(|s| s.is_some()));
    view! {
        {move || loaded.get().then(|| view! {
            <h3>"Instance"</h3>
            <div class="instance-settings">
                <label class="check">
                    <input type="checkbox" class="read-only-toggle"
                        prop:checked=move || status.get().is_some_and(|s| s.settings.read_only)
                        on:change=move |ev| save(InstanceSettingsUpdate { read_only: Some(event_target_checked(&ev)), ..Default::default() })/>
                    <span class="nowrap">"Read-only"</span>
                    <span class="muted small">" — the server keeps everything but accepts no changes; the apps keep people's edits and send them when you switch it off"</span>
                </label>
                <p class="instance-status small">{move || status.get().map(|s| {
                    let used = util::human_bytes(s.storage_bytes);
                    let of = s.settings.max_storage_mb.max().map(|mb| format!(" of {}", util::human_bytes(mb.saturating_mul(1024 * 1024)))).unwrap_or_default();
                    match s.read_only {
                        None if s.storage_full => format!("Full: the instance reached its storage limit ({used}{of}). Every vault takes no new content until something is deleted for good or you raise the limit."),
                        None => format!("Accepting changes. Storage: {used}{of}."),
                        Some(ReadOnly::Manual) => format!("Read-only, switched on by an administrator. Storage: {used}{of}."),
                        Some(ReadOnly::StorageFull) => format!("Read-only: the database reached its size limit ({used}{of}). Raise the limit to accept changes again."),
                        Some(ReadOnly::Other) => format!("Read-only. Storage: {used}{of}."),
                    }
                })}</p>
                <div class="limits">
                    <LimitField label="Accounts" value=users class="max-users"/>
                    <LimitField label="Agents" value=agents class="max-agents"/>
                    <LimitField label="Vaults" value=vaults class="max-vaults"/>
                    <LimitField label="Vaults per person" value=vaults_per_user class="vaults-per-user"/>
                    <LimitField label="Agents per person" value=agents_per_user class="agents-per-user"/>
                    <LimitField label="Quick notes per person" value=quick_per_user class="quick-notes-per-user"/>
                    <LimitField label="Instance storage (MiB)" value=storage class="max-storage"/>
                    <LimitField label="Storage per vault (MiB)" value=per_vault class="storage-per-vault"/>
                    <LimitField label="Personal storage (MiB)" value=quick_notes_storage class="quick-notes-storage"/>
                    <LimitField label="Drawings per vault" value=drawings_per_vault class="drawings-per-vault"/>
                    <LimitField label="Invitations waiting per person" value=invitations_pending class="invitations-pending"/>
                    <LimitField label="Invitations per person a day" value=invitations_per_day class="invitations-per-day"/>
                    <LimitField label="Changes per person a day (MiB)" value=writes_per_day class="writes-per-day"/>
                </div>
                <div class="row">
                    <button class="btn primary save-limits" on:click=move |_| save(InstanceSettingsUpdate {
                        max_users: Some(users.get_untracked()),
                        max_agents: Some(agents.get_untracked()),
                        max_vaults: Some(vaults.get_untracked()),
                        vaults_per_user: Some(vaults_per_user.get_untracked()),
                        agents_per_user: Some(agents_per_user.get_untracked()),
                        quick_notes_per_user: Some(quick_per_user.get_untracked()),
                        max_storage_mb: Some(storage.get_untracked()),
                        storage_per_vault_mb: Some(per_vault.get_untracked()),
                        quick_notes_storage_mb: Some(quick_notes_storage.get_untracked()),
                        drawings_per_vault: Some(drawings_per_vault.get_untracked()),
                        invitations_pending: Some(invitations_pending.get_untracked()),
                        invitations_per_day: Some(invitations_per_day.get_untracked()),
                        writes_per_day_mb: Some(writes_per_day.get_untracked()),
                        ..Default::default()
                    })>"Save limits"</button>
                </div>
                <p class="muted small">
                    "Limits apply to what is created from now on: nothing is removed when you \
                     lower one. Accounts count people who aren't disabled; a person's own limits \
                     are under Accounts. At the instance storage limit every vault is full until \
                     there is room again (deleting for good keeps working): on an instance of its \
                     own, the room a family or a team shares however they like. A vault at its \
                     storage limit takes no new content until something in it is deleted for good, \
                     or you give it more room (Vaults, below), and so many drawings, whoever draws \
                     them: give one vault more there too. Invitations: how many one person may \
                     have waiting for an answer, and send in a day (cancelled ones count for the \
                     day). Someone's Personal storage (quick notes, saved shapes) has its own \
                     storage limit, like how many quick notes they may keep: give one person more \
                     under Accounts → Limits. Changes a day: what one person (with their agents) \
                     may send in a day — notes, revisions, files, keys, sharing; at least 1 KiB \
                     each —, refilling over the day. Set it on a server many people share: \
                     emptying the trash makes room at once, but deleted things are kept for the \
                     undo period, so without it one person could fill the server for everyone."
                </p>
                <div class="row oldest-app">
                    <label class="limit-field">
                        <span class="limit-label">"Oldest app version"</span>
                        <input class="input small oldest-app-version" placeholder="0.6.0"
                            prop:value=move || oldest_app.get()
                            on:input=move |ev| oldest_app.set(event_target_value(&ev))/>
                    </label>
                    <button class="btn save-oldest-app" on:click=move |_| save(InstanceSettingsUpdate {
                        oldest_app_version: Some(oldest_app.get_untracked()),
                        ..Default::default()
                    })>"Save"</button>
                </div>
                <p class="muted small">{move || {
                    let build = status.get().map(|s| s.build_oldest_app_version).unwrap_or_default();
                    format!("Apps older than this (the command line now, desktop and phone apps later) are told to update instead of syncing, and keep their unsent edits; browsers get the current version with a reload. Empty: what this server's version needs ({build}).")
                }}</p>
                <div class="row account-page-settings">
                    <label class="limit-field">
                        <span class="limit-label">"Account page"</span>
                        <input class="input small account-page-url" placeholder="https://…"
                            prop:value=move || account_url.get()
                            on:input=move |ev| account_url.set(event_target_value(&ev))/>
                    </label>
                    <label class="limit-field">
                        <span class="limit-label">"Its link says"</span>
                        <input class="input small account-page-label" maxlength="60"
                            placeholder=move || notekpr_core::protocol::account_page_host(account_url.get().trim())
                                .map(|h| format!("Account at {h}")).unwrap_or_default()
                            prop:value=move || account_label.get()
                            on:input=move |ev| account_label.set(event_target_value(&ev))/>
                    </label>
                    <button class="btn save-account-page" on:click=move |_| save(InstanceSettingsUpdate {
                        account_page_url: Some(account_url.get_untracked()),
                        account_page_label: Some(account_label.get_untracked()),
                        ..Default::default()
                    })>"Save"</button>
                </div>
                <p class="muted small">"Where people manage their account outside this app — your sign-in provider's own page (password, two-factor), a hosted service's account page: the apps link to it from the menu under one's name and from Settings → Account. An http or https address; empty: no link. What the link says, if not “Account at” and its address."</p>
                <h4>"Public notes"</h4>
                <label class="check public-notes-setting">
                    <input type="checkbox" prop:checked=move || server.with(|s| s.public_notes)
                        on:change=move |ev| {
                            let on = event_target_checked(&ev);
                            server.update(|s| s.public_notes = on);
                            save(InstanceSettingsUpdate { public_notes: Some(on), ..Default::default() });
                        }/>
                    <span>"Owners can make notes public"
                        <span class="muted small">" — anyone with a note's link can read it, without an account. Off: no new public links, and every one stops working until this is on again."</span></span>
                </label>
                <TakeDown/>
                <h4>"Server"</h4>
                <div class="limits server-settings">
                    <SettingField label="Attachment size (MiB)" server=server get=|s| s.max_attachment_mb set=|s, n| s.max_attachment_mb = n class="max-attachment-mb"/>
                    <SettingField label="Update size (KiB)" server=server get=|s| s.max_update_kb set=|s, n| s.max_update_kb = n class="max-update-kb"/>
                    <SettingField label="Snapshot size (KiB; 0: automatic)" server=server get=|s| s.max_snapshot_kb set=|s, n| s.max_snapshot_kb = n class="max-snapshot-kb"/>
                    <SettingField label="Versions kept per note" server=server get=|s| s.snapshot_retention set=|s, n| s.snapshot_retention = n class="snapshot-retention"/>
                    <SettingField label="Seconds between versions" server=server get=|s| s.snapshot_cooldown_secs set=|s, n| s.snapshot_cooldown_secs = n class="snapshot-cooldown-secs"/>
                    <SettingField label="Days to undo deleting for good" server=server get=|s| s.purge_undo_days set=|s, n| s.purge_undo_days = n class="purge-undo-days"/>
                    <SettingField label="Days files stay after that" server=server get=|s| s.keep_deleted_files_days set=|s, n| s.keep_deleted_files_days = n class="keep-deleted-files-days"/>
                    <SettingField label="Requests per second" server=server get=|s| s.rate_limit_rps set=|s, n| s.rate_limit_rps = n class="rate-limit-rps"/>
                    <SettingField label="Sign-ins per minute" server=server get=|s| s.auth_rate_limit_per_min set=|s, n| s.auth_rate_limit_per_min = n class="auth-rate-limit-per-min"/>
                    <SettingField label="Requests per second per person" server=server get=|s| s.person_rate_limit_rps set=|s, n| s.person_rate_limit_rps = n class="person-rate-limit-rps"/>
                    <SettingField label="Suspend for (minutes; 0: never)" server=server get=|s| s.auto_suspend_minutes set=|s, n| s.auto_suspend_minutes = n class="auto-suspend-minutes"/>
                    <SettingField label="Browser sign-ins last (days)" server=server get=|s| s.session_ttl_days set=|s, n| s.session_ttl_days = n class="session-ttl-days"/>
                    <SettingField label="CLI sign-ins last (days)" server=server get=|s| s.device_session_ttl_days set=|s, n| s.device_session_ttl_days = n class="device-session-ttl-days"/>
                    <SettingField label="Agents' tokens last (seconds)" server=server get=|s| s.agent_token_ttl_secs set=|s, n| s.agent_token_ttl_secs = n class="agent-token-ttl-secs"/>
                    <SettingField label="Invitations wait (days)" server=server get=|s| s.invitation_days set=|s, n| s.invitation_days = n class="invitation-days"/>
                    <label class="limit-field user-directory">
                        <span class="limit-label">"Suggested when sharing"</span>
                        <select class="input small" on:change=move |ev| {
                            let d = match event_target_value(&ev).as_str() {
                                "search" => UserDirectory::Search,
                                _ => UserDirectory::Private,
                            };
                            server.update(|s| s.user_directory = d);
                        }>
                            <option value="private" selected=move || server.with(|s| s.user_directory != UserDirectory::Search)>"People they share with"</option>
                            <option value="search" selected=move || server.with(|s| s.user_directory == UserDirectory::Search)>"Everyone, by name"</option>
                        </select>
                    </label>
                </div>
                <div class="row">
                    <button class="btn primary save-server-settings" on:click=move |_| {
                        let s = server.get_untracked();
                        save(InstanceSettingsUpdate {
                            max_attachment_mb: Some(s.max_attachment_mb),
                            max_update_kb: Some(s.max_update_kb),
                            max_snapshot_kb: Some(s.max_snapshot_kb),
                            snapshot_retention: Some(s.snapshot_retention),
                            snapshot_cooldown_secs: Some(s.snapshot_cooldown_secs),
                            purge_undo_days: Some(s.purge_undo_days),
                            keep_deleted_files_days: Some(s.keep_deleted_files_days),
                            rate_limit_rps: Some(s.rate_limit_rps),
                            auth_rate_limit_per_min: Some(s.auth_rate_limit_per_min),
                            person_rate_limit_rps: Some(s.person_rate_limit_rps),
                            auto_suspend_minutes: Some(s.auto_suspend_minutes),
                            user_directory: Some(s.user_directory),
                            invitation_days: Some(s.invitation_days),
                            session_ttl_days: Some(s.session_ttl_days),
                            device_session_ttl_days: Some(s.device_session_ttl_days),
                            agent_token_ttl_secs: Some(s.agent_token_ttl_secs),
                            ..Default::default()
                        })
                    }>"Save server settings"</button>
                </div>
                <p class="muted small">
                    "These take effect at once, without a restart. Sizes: the largest attachment, \
                     the largest encrypted change (the apps split bigger edits to fit) and the \
                     largest snapshot — a note's whole state, which also carries a change too big \
                     for one update (automatic: 16 × the update size, at least 32 MiB). Versions: \
                     how many each note's history keeps, and how often one person adds one. \
                     Something deleted for good can be undone for so many days (0: gone at once; a \
                     shorter time applies to what was deleted already, too), and its files stay in \
                     the file store that many days longer, so that a database backup restored \
                     finds them: keep them at least as long as your backups. Rate limits count per \
                     address: raise them when many people share one (an office); and per person, \
                     from all their devices and agents. Someone whose apps keep sending what that \
                     refuses — a script not waiting as told — is suspended for so many minutes. A \
                     new length of sign-ins applies from the next sign-in. Sharing is by \
                     invitation: an invitation waits so many days to be answered (at most 90). \
                     When sharing, the apps suggest people one already shares a vault or a note \
                     with; on a server for a family or a company, everyone, by name. Anyone else \
                     is invited by their e-mail address, and the server answers the same whether \
                     it has an account or not."
                </p>
            </div>
        })}
    }
}

/// Take down a public link someone reported (docs/protocol.md §9): paste
/// it; only its id goes to the server, never the key after `#`.
#[component]
fn TakeDown() -> impl IntoView {
    let text = RwSignal::new(String::new());
    let found = RwSignal::new(None::<AdminPublicLink>);
    let err = RwSignal::new(None::<String>);
    let look = move || {
        err.set(None);
        found.set(None);
        let Some((id, _)) = notekpr_core::public::parse_address(&text.get_untracked()) else {
            err.set(Some("That isn't a public link of a note.".into()));
            return;
        };
        leptos::task::spawn_local(async move {
            match api::get::<AdminPublicLink>(&format!("/admin/public/{id}")).await {
                Ok(l) => found.set(Some(l)),
                Err(e) if e.status == 404 => {
                    err.set(Some("No such public link here (any more).".into()))
                }
                Err(e) => err.set(Some(e.message)),
            }
        });
    };
    let take_down = move |id: String| {
        leptos::task::spawn_local(async move {
            let asked = crate::ask::confirm("Take this public link down?")
                .text("It stops working for everyone at once, and can't be made again. The vault's owners see in its activity log that an administrator took it down.")
                .button("Take down")
                .danger();
            if !asked.await {
                return;
            }
            match api::delete(&format!("/admin/public/{id}")).await {
                Ok(()) => {
                    found.set(None);
                    text.set(String::new());
                    state::success("Taken down.");
                }
                Err(e) => err.set(Some(e.message)),
            }
        });
    };
    view! {
        <div class="take-down">
            <div class="row">
                <input class="input grow take-down-link" placeholder="A public link someone reported"
                    prop:value=move || text.get() on:input=move |ev| text.set(event_target_value(&ev))
                    on:keydown=move |ev| if ev.key() == "Enter" { look() }/>
                <button class="btn small" on:click=move |_| look()>"Look up"</button>
            </div>
            {move || err.get().map(|e| view! { <p class="alert error small">{e}</p> })}
            {move || found.get().map(|l| {
                let id = l.id.clone();
                view! {
                    <div class="take-down-found">
                        <span class="grow small">{format!(
                            "A note of {}'s vault {} · made {} · {}",
                            l.owner_name,
                            l.vault_id,
                            crate::util::date(l.created_at),
                            crate::util::human_bytes(l.size.max(0) as u64),
                        )}</span>
                        <button class="btn small danger" on:click=move |_| take_down(id.clone())>"Take down"</button>
                    </div>
                }
            })}
            <p class="muted small">"Someone reports a public link: paste it here. The server can't read what it shows — open the link to see it. Only its id is sent here; you see whose vault it is in, and can suspend or disable that account in People."</p>
        </div>
    }
}

/// A whole number among the server settings (`server`) being edited.
#[component]
fn SettingField(
    label: &'static str,
    server: RwSignal<InstanceSettings>,
    get: fn(&InstanceSettings) -> u32,
    set: fn(&mut InstanceSettings, u32),
    class: &'static str,
) -> impl IntoView {
    view! {
        <label class=format!("limit-field {class}")>
            <span class="limit-label">{label}</span>
            <NumberInput value=Signal::derive(move || u64::from(server.with_untracked(get)))
                set=Callback::new(move |n: u64| server.update(|s| set(s, u32::try_from(n).unwrap_or(u32::MAX))))/>
        </label>
    }
}

/// A limit: no limit, or at most a number.
#[component]
fn LimitField(label: &'static str, value: RwSignal<Limit>, class: &'static str) -> impl IntoView {
    let limited = Memo::new(move |_| value.get() != Limit::Unlimited);
    view! {
        <label class=format!("limit-field {class}")>
            <span class="limit-label">{label}</span>
            <select class="input small limit-kind" on:change=move |ev| {
                value.set(match event_target_value(&ev).as_str() {
                    "max" => Limit::Max(0),
                    _ => Limit::Unlimited,
                });
            }>
                <option value="unlimited" selected=move || !limited.get()>"No limit"</option>
                <option value="max" selected=move || limited.get()>"At most"</option>
            </select>
            {move || limited.get().then(|| view! { <NumberInput value=Signal::derive(move || value.get_untracked().max().unwrap_or(0)) set=Callback::new(move |n| value.set(Limit::Max(n)))/> })}
        </label>
    }
}

/// A person's own limit: the instance's default, no limit, or a number.
#[component]
fn AllowanceField(
    label: &'static str,
    value: RwSignal<Allowance>,
    default: Option<Limit>,
    class: &'static str,
) -> impl IntoView {
    let kind = Memo::new(move |_| match value.get() {
        Allowance::Default => "default",
        Allowance::Unlimited => "unlimited",
        Allowance::Max(_) => "max",
    });
    let default_label = match default {
        Some(Limit::Max(n)) => format!("Default ({n})"),
        Some(Limit::Unlimited) => "Default (no limit)".to_string(),
        None => "Default".to_string(),
    };
    view! {
        <label class=format!("limit-field {class}")>
            <span class="limit-label">{label}</span>
            <select class="input small limit-kind" on:change=move |ev| {
                value.set(match event_target_value(&ev).as_str() {
                    "max" => Allowance::Max(0),
                    "unlimited" => Allowance::Unlimited,
                    _ => Allowance::Default,
                });
            }>
                <option value="default" selected=move || kind.get() == "default">{default_label}</option>
                <option value="unlimited" selected=move || kind.get() == "unlimited">"No limit"</option>
                <option value="max" selected=move || kind.get() == "max">"At most"</option>
            </select>
            {move || (kind.get() == "max").then(|| view! { <NumberInput value=Signal::derive(move || match value.get_untracked() { Allowance::Max(n) => n, _ => 0 }) set=Callback::new(move |n| value.set(Allowance::Max(n)))/> })}
        </label>
    }
}

/// A whole number; made once, so typing isn't interrupted by re-renders.
#[component]
fn NumberInput(value: Signal<u64>, set: Callback<u64>) -> impl IntoView {
    view! {
        <input class="input small num limit-num" type="number" min="0" step="1"
            prop:value=value.get_untracked().to_string()
            on:input=move |ev| {
                if let Ok(n) = event_target_value(&ev).trim().parse::<u64>() {
                    set.run(n);
                }
            }/>
    }
}

/// Approve (or deny) a sign-in code shown by the CLI.
#[component]
pub fn DeviceCodePage(code: Option<String>) -> impl IntoView {
    let code_in = RwSignal::new(code.unwrap_or_default());
    let found = RwSignal::new(None::<DeviceCodeLookup>);
    let msg = RwSignal::new(None::<String>);
    let lookup = move || {
        let c = code_in.get_untracked();
        leptos::task::spawn_local(async move {
            match api::get::<DeviceCodeLookup>(&format!("/oauth/device?user_code={}", api::q(&c)))
                .await
            {
                Ok(l) => {
                    found.set(Some(l));
                    msg.set(None);
                }
                Err(_) => {
                    found.set(None);
                    msg.set(Some("That code is unknown or has expired.".into()));
                }
            }
        });
    };
    if !code_in.get_untracked().is_empty() {
        lookup();
    }
    let decide = move |approve: bool| {
        let Some(l) = found.get_untracked() else {
            return;
        };
        leptos::task::spawn_local(async move {
            match api::post::<_, ()>(
                "/oauth/device/decision",
                &DeviceCodeDecision {
                    user_code: l.user_code,
                    approve,
                },
            )
            .await
            {
                Ok(()) => {
                    found.set(None);
                    msg.set(Some(if approve {
                        "Signed in. Return to your terminal — it will now ask this browser to approve the new device's keys.".into()
                    } else {
                        "Request denied.".into()
                    }));
                }
                Err(e) => msg.set(Some(e.message)),
            }
        });
    };
    view! {
        <div class="page">
            <header class="page-head"><h1>"Sign in a device"</h1></header>
            <div class="page-body narrow">
                <p>"Enter the code shown by the notekpr desktop app or command-line client."</p>
                <form class="row" on:submit=move |ev| { ev.prevent_default(); lookup(); }>
                    <input class="input mono grow" placeholder="ABCD-EFGH" prop:value=move || code_in.get() on:input=move |ev| code_in.set(event_target_value(&ev))/>
                    <button class="btn" type="submit">"Continue"</button>
                </form>
                {move || msg.get().map(|m| view! { <div class="alert">{m}</div> })}
                {move || found.get().map(|l| view! {
                    <div class="alert">
                        <p>{format!("“{}” wants to sign in as you. Only continue if you started this yourself, just now.", l.client_name)}</p>
                        // Where it came from: a code someone sent you was asked for from their address.
                        <p class="muted small device-origin">
                            {format!("Requested {}", util::relative_time(l.created_at))}
                            {l.requested_from.map(|ip| view! { " from " <span class="mono">{ip}</span> })}
                            "."
                        </p>
                        <div class="row">
                            <button class="btn primary" on:click=move |_| decide(true)>"Allow"</button>
                            <button class="btn danger" on:click=move |_| decide(false)>"Deny"</button>
                        </div>
                    </div>
                })}
            </div>
        </div>
    }
}
