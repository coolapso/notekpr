//! Left sidebar: vault switcher, quick actions, quick notes, favorites,
//! recent, file tree.

use leptos::prelude::*;
use notekpr_core::protocol::Role;

use crate::actions;
use crate::state::{self, Modal, Route, ui};
use crate::util;
use crate::views::icons::Icon;
use crate::views::mentions::MentionsButton;
use crate::views::quick::QuickSection;
use crate::views::tree::Tree;
use crate::views::{SyncStatus, avatar, entry_icon, vault_icon};

fn role_badge(role: &Role, shared: bool) -> AnyView {
    match (role, shared) {
        (Role::Owner, false) => view! { <span class="badge" title="Private: only you"><Icon name="lock"/></span> }.into_any(),
        (Role::Owner, true) => view! { <span class="badge" title="Shared by you"><Icon name="users"/></span> }.into_any(),
        (Role::Admin, _) => view! { <span class="badge" title="Shared with you — you can edit and empty the trash"><Icon name="users"/></span> }.into_any(),
        (Role::Editor, _) => view! { <span class="badge" title="Shared with you — you can edit"><Icon name="users"/></span> }.into_any(),
        (Role::Viewer, _) => view! { <span class="badge" title="Shared with you — read only"><Icon name="eye"/></span> }.into_any(),
        (Role::Other(_), _) => view! { <span class="badge" title=format!("Shared with you — read only until you {}", crate::desktop::get_newer())><Icon name="eye"/></span> }.into_any(),
    }
}

#[component]
fn VaultSwitcher(vault: Memo<Option<String>>) -> impl IntoView {
    let ui = ui();
    let open = RwSignal::new(false);
    super::close_on_outside(open);
    let current = move || {
        let v = vault.get();
        ui.vaults
            .get()
            .into_iter()
            .find(|x| Some(&x.id) == v.as_ref())
    };
    view! {
        <div class="vault-switch">
            <button class="vault-btn" on:click=move |_| open.update(|o| *o = !*o) aria-haspopup="true">
                {move || vault_icon(current().as_ref())}
                <span class="vname">{move || current().map(|v| v.name).unwrap_or_else(|| "All vaults".into())}</span>
                {move || current().map(|v| role_badge(&v.role, v.shared))}
                <Icon name="chevron-down" class="caret"/>
            </button>
            <Show when=move || open.get()>
                <div class="menu vault-menu" on:click=move |_| open.set(false)>
                    <div class="menu-label">"Your vaults"</div>
                    {move || ui.vaults.get().into_iter().map(|v| {
                        let id = v.id.clone();
                        let err = v.error.clone();
                        view! {
                            <button class:archived=v.archived on:click=move |_| state::navigate(Route::Vault(id.clone()))>
                                {vault_icon(Some(&v))}
                                <span class="grow">{v.name.clone()}</span>
                                {role_badge(&v.role, v.shared)}
                                {err.map(|e| view! { <span class="small warn" title=e>"locked"</span> })}
                            </button>
                        }
                    }).collect_view()}
                    {move || {
                        let shared = ui.shared.get();
                        (!shared.is_empty()).then(|| view! {
                            <div class="menu-sep"></div>
                            <div class="menu-label">"Notes shared with me"</div>
                            {shared.into_iter().map(|s| {
                                let (v, n) = (s.vault.clone(), s.note.clone());
                                view! {
                                    <button title=format!("Shared by {}", s.owner) on:click=move |_| state::navigate(Route::Shared(v.clone(), n.clone()))>
                                        {entry_icon(s.icon.clone(), "file")}<span class="grow">{s.title.clone()}</span>
                                    </button>
                                }
                            }).collect_view()}
                        })
                    }}
                    <div class="menu-sep"></div>
                    <button on:click=move |_| ui.modal.set(Some(Modal::NewVault))><Icon name="plus"/>" New vault…"</button>
                    <button on:click=move |_| state::navigate(Route::Home)><Icon name="book"/>" All vaults"</button>
                </div>
            </Show>
        </div>
    }
}

#[component]
pub fn Sidebar() -> impl IntoView {
    let ui = ui();
    let user_menu = RwSignal::new(false);
    super::close_on_outside(user_menu);
    // The vault shown: the page's; on a page of no vault (quick notes and
    // quick notes themselves, settings, a note shared with us) the one shown
    // before, else the first, so the sidebar doesn't change under you. A
    // memo, so the tree is only rebuilt (losing which folders are open) for
    // another vault.
    let shown = Memo::new(move |before: Option<&Option<String>>| {
        let route = ui.route.get();
        if let Some(v) = route.vault()
            && !state::step(|c| c.is_quick_notes(v))
        {
            return Some(v.to_string());
        }
        if route == Route::Home {
            return None;
        }
        let vaults = ui.vaults.get();
        before
            .cloned()
            .flatten()
            .or_else(|| vaults.first().map(|v| v.id.clone()))
            .filter(|v| vaults.iter().any(|x| &x.id == v))
    });
    let vault = move || shown.get();
    let writable = move || {
        ui.vaults.get();
        vault().is_some_and(|v| state::step(|c| c.can_write(&v)))
    };
    let current_folder = move || {
        ui.route
            .get()
            .note()
            .and_then(|(v, n)| state::step(|c| c.entry(v, n)))
            .map(|e| notekpr_core::paths::parent(&e.path).to_string())
            .unwrap_or_default()
    };
    view! {
        <aside class="sidebar" aria-label="Navigation">
            <div class="sb-top">
                <VaultSwitcher vault=shown/>
                <div class="sb-search-row">
                    <button class="sb-search" on:click=move |_| ui.modal.set(Some(Modal::QuickSwitch))>
                        <Icon name="search"/><span>"Search"</span><kbd>{format!("{}+P", util::mod_key())}</kbd>
                    </button>
                    <MentionsButton/>
                </div>
                <Show when=writable>
                    <div class="sb-actions">
                        <button class="btn primary small grow" on:click=move |_| if let Some(v) = vault() { actions::new_note(&v, &current_folder()); }>
                            <Icon name="plus"/>" New note"</button>
                        <button class="icon-btn" title="New drawing" aria-label="New drawing" on:click=move |_| if let Some(v) = vault() { actions::new_drawing(&v, &current_folder()); }>
                            <Icon name="drawing"/></button>
                        <button class="icon-btn" title="New folder" aria-label="New folder" on:click=move |_| if let Some(v) = vault() {
                            ui.modal.set(Some(Modal::NewFolder { vault: v, parent: String::new() }));
                        }><Icon name="folder-plus"/></button>
                        // Into attachments/ where a new note would go: the open note's folder.
                        <button class="icon-btn" title="Upload files" aria-label="Upload files" on:click=move |_| if let Some(v) = vault() {
                            let folder = notekpr_core::paths::join(&current_folder(), notekpr_core::attachments::FOLDER);
                            actions::pick_files(false, "", move |files| {
                                leptos::task::spawn_local(async move {
                                    let n = actions::upload_files(&v, files, &folder).await.len();
                                    match n {
                                        0 => {}
                                        1 => state::success(format!("Uploaded the file to {folder}.")),
                                        n => state::success(format!("Uploaded {n} files to {folder}.")),
                                    }
                                });
                            });
                        }><Icon name="upload"/></button>
                    </div>
                </Show>
            </div>
            <nav class="sb-scroll">
                <QuickSection/>
                <crate::views::drawing::DrawingsSection vault=shown/>
                <Favorites/>
                <Recent vault=shown/>
                <SharedWithMe/>
                {move || match vault() {
                    Some(v) => {
                        let v2 = v.clone();
                        view! {
                            <div class="sb-section sb-notes">
                                <div class="sb-label">
                                    <span class="grow">"Notes"</span>
                                    {
                                        let v = v.clone();
                                        move || {
                                            ui.tree_rev.track();
                                            (writable() && actions::has_custom_order(&v, "")).then(|| {
                                                let v = v.clone();
                                                view! { <button class="icon-btn tiny sb-sort" title="Sort A–Z" aria-label="Sort A–Z"
                                                    on:click=move |_| actions::sort_folder(&v, "")><Icon name="sort"/></button> }
                                            })
                                        }
                                    }
                                    <button class="icon-btn tiny sb-graph" title=format!("Graph ({}+G)", util::mod_key()) aria-label="Graph"
                                        on:click={ let v = v.clone(); move |_| state::navigate(Route::Graph(v.clone())) }><Icon name="graph"/></button>
                                    <button class="icon-btn tiny" title="Vault settings" aria-label="Vault settings" on:click=move |_| ui.modal.set(Some(Modal::VaultSettings(v2.clone())))><Icon name="settings"/></button>
                                </div>
                                <Tree vault=v/>
                            </div>
                        }.into_any()
                    }
                    None => view! {
                        <div class="sb-section">
                            <div class="sb-label"><span>"Vaults"</span></div>
                            {move || ui.vaults.get().into_iter().map(|v| {
                                let id = v.id.clone();
                                view! { <button class="sb-link" on:click=move |_| state::navigate(Route::Vault(id.clone()))>
                                    {vault_icon(Some(&v))}<span class="grow">{v.name.clone()}</span>{role_badge(&v.role, v.shared)}</button> }
                            }).collect_view()}
                        </div>
                    }.into_any(),
                }}
            </nav>
            <div class="sb-bottom">
                {move || vault().map(|v| {
                    let v1 = v.clone();
                    let v2 = v.clone();
                    view! {
                        <button class="sb-link" on:click=move |_| state::navigate(Route::Trash(v1.clone()))><Icon name="trash"/>" Trash"</button>
                        <Show when=move || state::step(|c| c.is_owner(&v2))>
                            {
                                let v3 = v.clone();
                                view! { <button class="sb-link" on:click=move |_| ui.modal.set(Some(Modal::Share(v3.clone())))><Icon name="share"/>" Share vault"</button> }
                            }
                        </Show>
                    }
                })}
                <div class="sb-user">
                    <button class="user-btn" on:click=move |_| user_menu.update(|o| *o = !*o)>
                        {move || ui.user.get().map(|u| avatar(&u.display_name, &u.id))}
                        <span class="grow ellipsis">{move || ui.user.get().map(|u| u.display_name).unwrap_or_default()}</span>
                    </button>
                    <SyncStatus/>
                    <Show when=move || user_menu.get()>
                        <div class="menu up" on:click=move |_| user_menu.set(false)>
                            {crate::desktop::is_desktop().then(|| view! {
                                <super::accounts::AccountsMenu/>
                                <div class="menu-sep"></div>
                            })}
                            <button on:click=move |_| state::navigate(Route::Settings("account".into()))><Icon name="settings"/>" Settings"</button>
                            {move || super::account_page().map(|p| view! {
                                <a class="account-page" href=p.url.clone() title=p.url target="_blank" rel="noopener noreferrer"><Icon name="users"/>{format!(" {} ↗", p.label)}</a>
                            })}
                            {move || super::feedback_url().map(|url| view! {
                                <a class="feedback-page" href=url.clone() title=url target="_blank" rel="noopener noreferrer"><Icon name="comment"/>" Feedback ↗"</a>
                            })}
                            <button on:click=move |_| state::navigate(Route::Settings("devices".into()))><Icon name="device"/>" Devices"</button>
                            <button on:click=move |_| ui.modal.set(Some(Modal::Help))><Icon name="keyboard"/>" Keyboard shortcuts"</button>
                            <button on:click=move |_| state::set_ui_prefs(|p| p.theme = match p.theme.as_str() { "dark" => "light".into(), "light" => "system".into(), _ => "dark".into() })>
                                <Icon name="moon"/>{move || format!(" Theme: {}", ui.ui_prefs.get().theme)}</button>
                            // Notes only on this computer: nothing to sign out of.
                            {(!crate::desktop::this_computer()).then(|| view! {
                                <div class="menu-sep"></div>
                                <button on:click=move |_| leptos::task::spawn_local(state::sign_out())><Icon name="logout"/>" Sign out"</button>
                            })}
                        </div>
                    </Show>
                </div>
            </div>
        </aside>
    }
}

#[component]
fn Favorites() -> impl IntoView {
    let ui = ui();
    let items = move || {
        ui.prefs_rev.get();
        ui.tree_rev.get();
        state::step(|c| {
            c.prefs
                .favorites
                .iter()
                .filter_map(|(v, n)| {
                    let e = c.entry(v, n)?;
                    Some((
                        v.clone(),
                        n.clone(),
                        e.title().to_string(),
                        state::EntryIcon::of(&e),
                    ))
                })
                .collect::<Vec<_>>()
        })
    };
    view! {
        <Show when=move || !items().is_empty()>
            <div class="sb-section">
                <div class="sb-label"><span>"Favorites"</span></div>
                {move || items().into_iter().map(|(v, n, t, icon)| {
                    view! { <button class="sb-link" on:click=move |_| state::navigate(Route::Note(v.clone(), n.clone()))>
                        {entry_icon(icon, "star")}<span class="grow ellipsis">{t}</span></button> }
                }).collect_view()}
            </div>
        </Show>
    }
}

#[component]
fn Recent(vault: Memo<Option<String>>) -> impl IntoView {
    let ui = ui();
    let items = move || {
        ui.prefs_rev.get();
        ui.tree_rev.get();
        let cur = vault.get();
        state::step(|c| {
            c.prefs
                .recent
                .iter()
                .filter(|(v, _)| cur.as_ref().is_none_or(|x| x == v))
                .filter_map(|(v, n)| {
                    let e = c.entry(v, n)?;
                    Some((
                        v.clone(),
                        n.clone(),
                        e.title().to_string(),
                        state::EntryIcon::of(&e),
                    ))
                })
                .take(5)
                .collect::<Vec<_>>()
        })
    };
    view! {
        <Show when=move || !items().is_empty()>
            <div class="sb-section">
                <div class="sb-label"><span>"Recent"</span></div>
                {move || items().into_iter().map(|(v, n, t, icon)| {
                    view! { <button class="sb-link" on:click=move |_| state::navigate(Route::Note(v.clone(), n.clone()))>
                        {entry_icon(icon, "clock")}<span class="grow ellipsis">{t}</span></button> }
                }).collect_view()}
            </div>
        </Show>
    }
}

/// Notes shared with us individually (without their vault).
#[component]
fn SharedWithMe() -> impl IntoView {
    let ui = ui();
    view! {
        <Show when=move || !ui.shared.get().is_empty()>
            <div class="sb-section">
                <div class="sb-label"><span>"Shared with me"</span></div>
                {move || ui.shared.get().into_iter().map(|s| {
                    let (v, n) = (s.vault.clone(), s.note.clone());
                    let (v2, n2) = (s.vault.clone(), s.note.clone());
                    let active = move || ui.route.get() == Route::Shared(v2.clone(), n2.clone());
                    let hint = format!("Shared by {}{}", s.owner, if s.role.can_write() { "" } else { " · read only" });
                    view! {
                        <button class="sb-link" class:active=active title=hint on:click=move |_| state::navigate(Route::Shared(v.clone(), n.clone()))>
                            {entry_icon(s.icon.clone(), if s.role.can_write() { "file" } else { "eye" })}<span class="grow ellipsis">{s.title.clone()}</span>
                        </button>
                    }
                }).collect_view()}
            </div>
        </Show>
    }
}
