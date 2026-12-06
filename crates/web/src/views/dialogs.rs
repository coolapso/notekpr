//! Modal dialogs.

use super::focus_on_mount;
use leptos::html;
use leptos::prelude::Update;
use leptos::prelude::*;
use notekpr_core::doc::{EntryKind, Picture};
use notekpr_core::engine::PinStatus;
use notekpr_core::protocol::*;

use crate::actions;
use crate::state::{self, Modal, Route, step, ui};
use crate::views::avatar;
use crate::views::icons::Icon;
use crate::{api, knowledge, render};
use crate::{ask, emoji, notion, util};

#[component]
pub(crate) fn Dialog(
    #[prop(into)] title: String,
    #[prop(optional)] wide: bool,
    children: Children,
) -> impl IntoView {
    let ui = ui();
    let label = title.clone();
    let root = NodeRef::<html::Div>::new();
    // Focus moves into the dialog at once, before the next key: a key typed
    // right after opening it (Ctrl+/, then Tab) would otherwise go to the
    // note behind it. An input inside takes the focus next.
    Effect::new(move |_| {
        if let Some(el) = root.get() {
            let inside = util::document()
                .active_element()
                .is_some_and(|a| el.contains(Some(&a)));
            if !inside {
                remember_focus();
                let _ = el.focus();
            }
        }
    });
    view! {
        <div class="modal-back" on:mousedown=move |_| ui.modal.set(None)>
            <div class="modal" class:wide=wide role="dialog" aria-modal="true" aria-label=label tabindex="-1" node_ref=root
                on:mousedown=|ev| ev.stop_propagation()
                on:keydown=move |ev: web_sys::KeyboardEvent| {
                    if ev.key() == "Tab" && let Some(el) = root.get() {
                        trap_focus(&el, &ev);
                    }
                }>
                <header>
                    <h2>{title}</h2>
                    <button class="icon-btn" title="Close" aria-label="Close" on:click=move |_| ui.modal.set(None)><Icon name="x"/></button>
                </header>
                <div class="modal-body">{children()}</div>
            </div>
        </div>
    }
}

/// Notes only on this computer (the desktop app's own server): what needs
/// a server says so where it would be, and how to move there.
#[component]
pub(crate) fn NeedsServer(
    what: &'static str,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    view! {
        <p class="needs-server">{format!("{what} needs a notekpr server: your notes are only on this computer.")}</p>
        {children.map(|c| c())}
        <p class="muted small">"To move your notes to a server: export them under Settings → Account, choose the server under Settings → Desktop app, sign in there and import the export."</p>
    }
}

/// Keep Tab and Shift+Tab inside the dialog.
pub(super) fn trap_focus(root: &web_sys::HtmlElement, ev: &web_sys::KeyboardEvent) {
    use wasm_bindgen::JsCast;
    let Ok(list) = root.query_selector_all(
        "button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex='-1'])",
    ) else {
        return;
    };
    let items: Vec<web_sys::HtmlElement> = (0..list.length())
        .filter_map(|i| list.item(i)?.dyn_into().ok())
        .collect();
    let (Some(first), Some(last)) = (items.first(), items.last()) else {
        return;
    };
    let active = util::document().active_element();
    let at = |e: &web_sys::HtmlElement| {
        active
            .as_ref()
            .is_some_and(|a| a == e.unchecked_ref::<web_sys::Element>())
    };
    let outside = !active.as_ref().is_some_and(|a| root.contains(Some(a)))
        || active
            .as_ref()
            .is_some_and(|a| a == root.unchecked_ref::<web_sys::Element>());
    if ev.shift_key() && (at(first) || outside) {
        ev.prevent_default();
        let _ = last.focus();
    } else if !ev.shift_key() && (at(last) || outside) {
        ev.prevent_default();
        let _ = first.focus();
    }
}

thread_local! {
    /// What had the focus before a dialog opened; it gets it back afterwards.
    static RETURN_FOCUS: std::cell::RefCell<Option<web_sys::HtmlElement>> = const { std::cell::RefCell::new(None) };
}

/// Remember what has the focus, for when the dialogs close: what had it
/// before the first one opened (the dialog and [`ModalHost`] may come to it
/// in either order, so never something in a dialog).
fn remember_focus() {
    use wasm_bindgen::JsCast;
    RETURN_FOCUS.with(|r| {
        let mut r = r.borrow_mut();
        if r.is_none() {
            *r = util::document()
                .active_element()
                .filter(|a| a.closest(".modal").ok().flatten().is_none())
                .and_then(|a| a.dyn_into().ok());
        }
    });
}

#[component]
pub fn ModalHost() -> impl IntoView {
    let ui = ui();
    Effect::new(move |was_open: Option<bool>| {
        let open = ui.modal.with(|m| m.is_some());
        match (was_open.unwrap_or(false), open) {
            (false, true) => remember_focus(),
            (true, false) => {
                if let Some(el) = RETURN_FOCUS.with(|r| r.borrow_mut().take()) {
                    let _ = el.focus();
                }
            }
            _ => {}
        }
        open
    });
    view! {
        {move || ui.modal.get().map(|m| match m {
            Modal::QuickSwitch => view! { <QuickSwitch/> }.into_any(),
            Modal::Accounts => view! {
                <Dialog title="Accounts">
                    <super::accounts::AccountsList/>
                    <super::accounts::AddAccount/>
                </Dialog>
            }.into_any(),
            Modal::Search(q) => view! { <SearchDialog initial=q/> }.into_any(),
            Modal::NewVault => view! { <NewVault/> }.into_any(),
            Modal::Share(_) | Modal::ShareNote(..) if crate::desktop::this_computer() => view! {
                <Dialog title="Sharing"><NeedsServer what="Sharing"/></Dialog>
            }.into_any(),
            Modal::Share(v) => view! { <Share vault=v/> }.into_any(),
            Modal::ShareNote(v, n) => view! { <ShareNote vault=v note=n/> }.into_any(),
            Modal::VaultSettings(v) => view! { <VaultSettings vault=v/> }.into_any(),
            Modal::History(v, n) => view! { <History vault=v note=n/> }.into_any(),
            Modal::ApproveDevice(d) => view! { <ApproveDevice device=d/> }.into_any(),
            Modal::Help => view! { <Help/> }.into_any(),
            Modal::Rename { vault, id } => view! { <RenameDialog vault=vault id=id/> }.into_any(),
            Modal::NewFolder { vault, parent } => view! { <NewFolder vault=vault parent=parent/> }.into_any(),
            Modal::Move { vault, id } => view! { <MoveDialog vault=vault id=id/> }.into_any(),
            Modal::Import(v) => view! { <ImportDialog vault=v/> }.into_any(),
            Modal::DeleteAccount => view! { <DeleteAccountDialog/> }.into_any(),
            Modal::MoveToVault { vault, what } => view! { <super::quick::MoveToVaultDialog vault=vault what=what/> }.into_any(),
            Modal::EntryIcon { vault, id, path, folder } => view! { <EntryIconDialog vault=vault id=id path=path folder=folder/> }.into_any(),
        })}
    }
}

// ------------------------------------------------------------------ quick switcher

#[component]
fn QuickSwitch() -> impl IntoView {
    let ui = ui();
    let q = RwSignal::new(String::new());
    let sel = RwSignal::new(0usize);
    let input = NodeRef::<html::Input>::new();
    Effect::new(move |_| {
        if let Some(i) = input.get() {
            let _ = i.focus();
        }
    });
    let results = Memo::new(move |_| knowledge::quick(&q.get()));
    let current_vault = ui.route.get_untracked().vault().map(str::to_string);
    let open = move |i: usize| {
        let r = results.get_untracked();
        if let Some((v, id, _, _)) = r.get(i) {
            ui.modal.set(None);
            state::navigate(if step(|c| state::is_member(c, v)) {
                Route::Note(v.clone(), id.clone())
            } else {
                Route::Shared(v.clone(), id.clone())
            });
        } else if let Some(v) = current_vault.clone() {
            // No match: create a note with that title.
            let title = q.get_untracked();
            if !title.trim().is_empty() && state::step(|c| c.can_write(&v)) {
                ui.modal.set(None);
                leptos::task::spawn_local(async move {
                    if let Some(id) = actions::create_note_with(&v, "", &title, "").await {
                        state::navigate(Route::Note(v, id));
                    }
                });
            }
        }
    };
    let open2 = open.clone();
    view! {
        <div class="modal-back" on:mousedown=move |_| ui.modal.set(None)>
            <div class="modal palette" role="dialog" aria-label="Go to note" on:mousedown=|ev| ev.stop_propagation()>
                <div class="palette-input">
                    <Icon name="search"/>
                    <input node_ref=input placeholder="Jump to a note, or type a new title…" prop:value=move || q.get()
                        on:input=move |ev| { q.set(event_target_value(&ev)); sel.set(0); }
                        on:keydown=move |ev: web_sys::KeyboardEvent| match ev.key().as_str() {
                            "ArrowDown" => { ev.prevent_default(); sel.update(|s| *s = (*s + 1).min(results.get_untracked().len().saturating_sub(1))); }
                            "ArrowUp" => { ev.prevent_default(); sel.update(|s| *s = s.saturating_sub(1)); }
                            "Enter" => { ev.prevent_default(); open(sel.get_untracked()); }
                            _ => {}
                        }/>
                    <button class="btn ghost small" on:click=move |_| ui.modal.set(Some(Modal::Search(q.get_untracked())))>"Full search"</button>
                </div>
                <div class="palette-list">
                    {move || {
                        let r = results.get();
                        if r.is_empty() {
                            let t = q.get();
                            return view! { <div class="palette-empty muted">{if t.trim().is_empty() { "No notes yet.".to_string() } else { format!("Press Enter to create “{t}”") }}</div> }.into_any();
                        }
                        r.into_iter().enumerate().map(|(i, (vid, id, path, vname))| {
                            let open = open2.clone();
                            let icon = step(|c| c.entry(&vid, &id)).as_ref().and_then(state::EntryIcon::of);
                            view! {
                                <button class="palette-item" class:sel=move || sel.get() == i on:mouseenter=move |_| sel.set(i) on:click=move |_| open(i)>
                                    {super::entry_icon(icon, "file")}
                                    <span class="grow ellipsis">{notekpr_core::paths::title(&path).to_string()}</span>
                                    <span class="muted small ellipsis">{match notekpr_core::paths::parent(&path) {
                                        "" => vname,
                                        folder => format!("{vname} · {folder}"),
                                    }}</span>
                                </button>
                            }
                        }).collect_view().into_any()
                    }}
                </div>
            </div>
        </div>
    }
}

// ------------------------------------------------------------------ search

fn highlighted(snippet: &str, hl: &[(usize, usize)]) -> String {
    let chars: Vec<char> = snippet.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    for (a, b) in hl {
        if *a < i || *b > chars.len() {
            continue;
        }
        let pre: String = chars[i..*a].iter().collect();
        crate::editor::syntax::escape(&pre, &mut out);
        out.push_str("<mark>");
        let m: String = chars[*a..*b].iter().collect();
        crate::editor::syntax::escape(&m, &mut out);
        out.push_str("</mark>");
        i = *b;
    }
    let rest: String = chars[i.min(chars.len())..].iter().collect();
    crate::editor::syntax::escape(&rest, &mut out);
    out
}

#[component]
fn SearchDialog(initial: String) -> impl IntoView {
    let ui = ui();
    let q = RwSignal::new(initial);
    let scope = RwSignal::new(ui.route.get_untracked().vault().map(str::to_string));
    let input = NodeRef::<html::Input>::new();
    Effect::new(move |_| {
        if let Some(i) = input.get() {
            let _ = i.focus();
        }
    });
    let results = Memo::new(move |_| {
        ui.content_rev.get();
        knowledge::search_all(&q.get(), scope.get().as_deref())
            .into_iter()
            .map(|h| (h.vault, h.vault_name, h.id, h.path, h.snippet, h.highlights))
            .collect::<Vec<_>>()
    });
    view! {
        <Dialog title="Search" wide=true>
            <div class="search-bar">
                <input class="input" node_ref=input placeholder="Search notes…  (tag:x  folder:y  \"exact phrase\")"
                    prop:value=move || q.get() on:input=move |ev| q.set(event_target_value(&ev))/>
                <select class="input" on:change=move |ev| { let v = event_target_value(&ev); scope.set(if v.is_empty() { None } else { Some(v) }); }>
                    <option value="" selected=move || scope.get().is_none()>"All vaults"</option>
                    {move || ui.vaults.get().into_iter().map(|v| {
                        let id = v.id.clone();
                        let id2 = v.id.clone();
                        view! { <option value=id selected=move || scope.get().as_deref() == Some(id2.as_str())>{v.name.clone()}</option> }
                    }).collect_view()}
                </select>
            </div>
            <p class="muted small">"Search runs on this device over your decrypted notes; the server never sees your queries."</p>
            <div class="results">
                {move || {
                    let r = results.get();
                    if q.get().trim().is_empty() {
                        return view! { <p class="muted">"Type to search."</p> }.into_any();
                    }
                    if r.is_empty() {
                        return view! { <p class="muted">"No matches."</p> }.into_any();
                    }
                    r.into_iter().map(|(v, vname, id, path, snippet, hl)| {
                        let html = highlighted(&snippet, &hl);
                        view! {
                            <button class="result" on:click=move |_| { ui.modal.set(None); state::navigate(Route::Note(v.clone(), id.clone())); }>
                                <div class="r-title">{notekpr_core::paths::title(&path).to_string()}<span class="muted small">{format!("  {vname} / {path}")}</span></div>
                                <div class="r-snip" inner_html=html></div>
                            </button>
                        }
                    }).collect_view().into_any()
                }}
            </div>
        </Dialog>
    }
}

// ------------------------------------------------------------------ vaults

#[component]
fn NewVault() -> impl IntoView {
    let ui = ui();
    let name = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    view! {
        <Dialog title="New vault">
            <p class="muted">"A vault is a separate collection of notes with its own encryption key and its own people. Use one for private notes, one for the family, one per project…"</p>
            <form class="stack" on:submit=move |ev| {
                ev.prevent_default();
                busy.set(true);
                let n = name.get_untracked();
                leptos::task::spawn_local(async move {
                    if let Some(id) = actions::create_vault(n).await {
                        ui.modal.set(None);
                        state::navigate(Route::Vault(id));
                    }
                    busy.set(false);
                });
            }>
                <input class="input" placeholder="Vault name (e.g. Family)" use:focus_on_mount prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))/>
                <button class="btn primary" type="submit" disabled=move || busy.get() || name.get().trim().is_empty()>"Create vault"</button>
            </form>
        </Dialog>
    }
}

#[component]
fn Share(vault: String) -> impl IntoView {
    let ui = ui();
    let members = RwSignal::new(Vec::<MemberInfo>::new());
    let q = RwSignal::new(String::new());
    let found = RwSignal::new(Vec::<PublicUser>::new());
    let role = RwSignal::new(Role::Editor);
    let err = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let v = vault.clone();
    let reload = move || {
        let v = v.clone();
        leptos::task::spawn_local(async move {
            match api::get::<Vec<MemberInfo>>(&format!("/vaults/{v}/members")).await {
                Ok(m) => {
                    step(|c| {
                        for x in &m {
                            c.users.insert(x.user.id.clone(), x.user.clone());
                        }
                    });
                    members.set(m);
                }
                Err(e) => err.set(Some(e.message)),
            }
        });
    };
    // Again whenever invitations change: someone who accepted is added
    // while this is open.
    let r = reload.clone();
    Effect::new(move |_| {
        ui.invitations.track();
        r();
    });
    let timer = StoredValue::new(None::<i32>);
    let do_search = move |text: String| search_people(text, q, found, timer);
    let (vname, me) = step(|c| (c.vault_name(&vault), c.user_id.clone()));
    let (vs, vr, vm) = (vault.clone(), vault.clone(), vault.clone());
    let reload2 = reload.clone();
    let reload3 = reload.clone();
    view! {
        <Dialog title=format!("Share “{vname}”") wide=true>
            {move || err.get().map(|e| view! { <div class="alert error">{e}</div> })}
            <div class="share-add">
                <input class="input grow" placeholder=INVITE_PLACEHOLDER prop:value=move || q.get() on:input=move |ev| do_search(event_target_value(&ev))/>
                <select class="input share-role" on:change=move |ev| role.set(member_role(&event_target_value(&ev)))>
                    <option value="admin" title=ADMIN_HINT>"Admin"</option>
                    <option value="editor" selected=true>"Can edit"</option>
                    <option value="viewer">"Can view"</option>
                </select>
            </div>
            <div class="found">
                {move || found.get().into_iter().filter(|u| !members.get().iter().any(|m| m.user.id == u.id)).map(|u| {
                    let v = vs.clone();
                    let u2 = u.clone();
                    let agent = u.kind == PrincipalKind::Agent;
                    let fp = actions::fingerprint(&u);
                    let reload = reload2.clone();
                    let pin = actions::pin_status(&u);
                    view! {
                        <div class="person">
                            {avatar(&u.display_name, &u.id)}
                            <div class="grow">
                                <div>{u.display_name.clone()}{(u.kind == PrincipalKind::Agent).then(|| view! { <span class="tag-agent">"agent"</span> })}</div>
                                <div class="muted small">{u.email.clone().unwrap_or_default()}</div>
                                {fp.map(|f| view! { <div class="fp" title="Key fingerprint — compare it with the person to be sure the key is really theirs">{f}</div> })}
                                {(pin == Some(PinStatus::Changed)).then(|| view! { <div class="alert error small">"This person's key changed since you last shared with them. Verify the fingerprint before sharing."</div> })}
                                {(agent && u.account_key.is_none()).then(|| view! { <div class="muted small">"Hasn't set up encryption yet — it gets access once it has."</div> })}
                            </div>
                            {(pin == Some(PinStatus::Changed)).then(|| { let u3 = u.clone(); view! {
                                <button class="btn small" on:click=move |_| { let u3 = u3.clone(); leptos::task::spawn_local(async move { actions::trust_key(&u3).await; state::success("New key trusted."); }); }>"I verified it"</button>
                            }})}
                            {agent.then(|| view! {
                                <Show when=move || role.get() == Role::Admin>
                                    <span class="muted small">"Agents can't be admins"</span>
                                </Show>
                            })}
                            // People are invited; one's own agents join at once.
                            <button class="btn small primary" disabled=move || busy.get() || (agent && role.get() == Role::Admin) on:click=move |_| {
                                busy.set(true);
                                err.set(None);
                                let (v, u, r) = (v.clone(), u2.clone(), role.get_untracked());
                                let reload = reload.clone();
                                leptos::task::spawn_local(async move {
                                    let done = if agent {
                                        actions::share(&v, &u, r).await
                                    } else {
                                        actions::invite(&v, None, &actions::InviteTo::User(u), r, false).await
                                    };
                                    match done {
                                        Ok(()) => { q.set(String::new()); found.set(vec![]); reload(); }
                                        Err(e) => err.set(Some(e)),
                                    }
                                    busy.set(false);
                                });
                            }>{if agent { "Add" } else { "Invite" }}</button>
                        </div>
                    }
                }).collect_view()}
                <InviteAddress q=q found=found busy=busy err=err on_invite=Callback::new({
                    let v = vault.clone();
                    move |a: String| {
                        let (v, r) = (v.clone(), role.get_untracked());
                        leptos::task::spawn_local(async move {
                            match actions::invite(&v, None, &actions::InviteTo::Email(a), r, false).await {
                                Ok(()) => { q.set(String::new()); found.set(vec![]); }
                                Err(e) => err.set(Some(e)),
                            }
                            busy.set(false);
                        });
                    }
                })/>
            </div>
            <Invited vault=vault.clone() note=None/>
            <h3>"People with access"</h3>
            <div class="people">
                {move || members.get().into_iter().map(|m| {
                    let is_me = m.user.id == me;
                    let (v, uid) = (vr.clone(), m.user.id.clone());
                    let (v2, uid2) = (vm.clone(), m.user.id.clone());
                    let reload = reload3.clone();
                    let reload_b = reload3.clone();
                    let fp = actions::fingerprint(&m.user);
                    let (vouched, changed) = step(|c| {
                        (state::vouched(c, &vr, &m), state::member_log(c, &vr).key_changed(&m))
                    });
                    let verify = (changed && !m.has_current_key).then(|| {
                        let (u, v) = (m.user.clone(), vr.clone());
                        let reload = reload3.clone();
                        move |_| {
                            let (u, v, reload) = (u.clone(), v.clone(), reload.clone());
                            leptos::task::spawn_local(async move {
                                actions::trust_key(&u).await;
                                actions::grant_missing_keys(&v).await;
                                reload();
                            });
                        }
                    });
                    view! {
                        <div class="person">
                            {avatar(&m.user.display_name, &m.user.id)}
                            <div class="grow">
                                <div>{m.user.display_name.clone()}{is_me.then_some(" (you)")}{(m.user.kind == PrincipalKind::Agent).then(|| view! { <span class="tag-agent">"agent"</span> })}</div>
                                <div class="muted small">{m.user.email.clone().unwrap_or_default()}{(!m.has_current_key).then_some(" · waiting for keys")}</div>
                                {fp.map(|f| view! { <div class="fp">{f}</div> })}
                                {(!vouched && changed).then(|| view! { <div class="alert error small key-changed">"Their encryption key changed since they were added — for example, they reset their account, or someone is intercepting. Until you've compared fingerprints with them, they don't get the vault's new key."</div> })}
                                {(!vouched && !changed).then(|| view! { <div class="alert error small unvouched">"Not added by the vault's owners: the server lists this person, but the owners' signed member list doesn't. They don't get the vault key; tell your administrator."</div> })}
                            </div>
                            {verify.map(|f| view! { <button class="btn small verify-key" on:click=f>"I verified it"</button> })}
                            {
                                // People with keys can be owners; the last one stays.
                                let can_own = m.user.kind != PrincipalKind::Agent && m.user.account_key.is_some();
                                let was_owner = m.role == Role::Owner;
                                let was = role_value(&m.role);
                                let name = m.user.display_name.clone();
                                view! {
                                    <select class="input small member-role" on:change=move |ev| {
                                        let select: web_sys::HtmlSelectElement = event_target(&ev);
                                        let r = member_role(&select.value());
                                        let question = match (&r, was_owner, is_me) {
                                            (Role::Owner, _, _) => Some(ask::confirm(format!("Make {name} an owner?"))
                                                .text("Owners are equal: they manage people, keys and settings, can remove other owners — you too — and can delete the vault.")
                                                .button("Make owner")),
                                            (_, true, true) => Some(ask::confirm("Stop being an owner?")
                                                .text("You won't manage people or the vault's settings any more.")
                                                .button("Stop being an owner")
                                                .danger()),
                                            _ => None,
                                        };
                                        let (v, u) = (v.clone(), uid.clone());
                                        let reload = reload.clone();
                                        leptos::task::spawn_local(async move {
                                            if let Some(q) = question && !q.await {
                                                // Shows what it was again.
                                                select.set_value(was);
                                                return;
                                            }
                                            actions::set_role(&v, &u, r).await;
                                            reload();
                                        });
                                    }>
                                        {(can_own || was_owner).then(|| view! {
                                            <option value="owner" title=OWNER_HINT selected=was_owner>"Owner"</option>
                                        })}
                                        {(m.user.kind != PrincipalKind::Agent).then(|| view! {
                                            <option value="admin" title=ADMIN_HINT selected=m.role == Role::Admin>"Admin"</option>
                                        })}
                                        <option value="editor" selected=m.role == Role::Editor>"Can edit"</option>
                                        <option value="viewer" selected=m.role == Role::Viewer>"Can view"</option>
                                        {other_role(&m.role)}
                                    </select>
                                    {(!is_me).then(|| view! {
                                        <button class="icon-btn remove-member" title="Remove access (rotates the vault key)" aria-label="Remove access (rotates the vault key)" on:click=move |_| {
                                            let (v, u) = (v2.clone(), uid2.clone());
                                            let reload = reload_b.clone();
                                            leptos::task::spawn_local(async move {
                                                let asked = ask::confirm("Remove this person?")
                                                    .text("They keep anything they already downloaded, but can't read anything new.")
                                                    .button("Remove")
                                                    .danger();
                                                if asked.await {
                                                    actions::remove_member(&v, &u).await;
                                                    reload();
                                                }
                                            });
                                        }><Icon name="x"/></button>
                                    })}
                                }
                            }
                        </div>
                    }
                }).collect_view()}
            </div>
            <p class="muted small">"Owners manage people and the vault's settings, and can delete it; a vault can have several, all equal. Admins can also edit, empty the trash and see the activity log."</p>
            <p class="muted small"><Icon name="shield"/>" Sharing sends the vault key encrypted to each person's own key, once they accept your invitation. The server can't read it, and every change to who has access is signed by an owner. Removing someone rotates the key."</p>
            {let _ = ui;}
        </Dialog>
    }
}

const ADMIN_HINT: &str = "Can edit, empty the trash and see the activity log";
const OWNER_HINT: &str = "Manages people, keys and settings, and can delete the vault — like you";

/// A role from a newer version, shown as its name until the page is
/// reloaded (the app updated): it can't be chosen.
fn other_role(role: &Role) -> Option<impl IntoView + use<>> {
    let Role::Other(name) = role else { return None };
    let name = name.clone();
    Some(
        view! { <option value="" selected disabled title=format!("A role from a newer version of notekpr: {} to see it", crate::desktop::get_newer())>{name}</option> },
    )
}

/// A role's value in a role `<select>` (see [`member_role`]).
fn role_value(role: &Role) -> &'static str {
    match role {
        Role::Owner => "owner",
        Role::Admin => "admin",
        Role::Editor => "editor",
        Role::Viewer => "viewer",
        Role::Other(_) => "",
    }
}

/// A vault member's role as chosen in a role `<select>`.
fn member_role(value: &str) -> Role {
    match value {
        "owner" => Role::Owner,
        "admin" => Role::Admin,
        "viewer" => Role::Viewer,
        _ => Role::Editor,
    }
}

/// Debounced people search shared by the sharing dialogs.
fn search_people(
    text: String,
    q: RwSignal<String>,
    found: RwSignal<Vec<PublicUser>>,
    timer: StoredValue<Option<i32>>,
) {
    q.set(text.clone());
    if let Some(t) = timer.get_value() {
        util::clear_timeout(t);
    }
    timer.set_value(Some(util::set_timeout(250, move || {
        leptos::task::spawn_local(async move {
            if text.trim().len() < 2 {
                found.set(vec![]);
                return;
            }
            if let Ok(u) =
                api::get::<Vec<PublicUser>>(&format!("/users/search?q={}", api::q(text.trim())))
                    .await
            {
                found.set(u);
            }
        });
    })));
}

const INVITE_PLACEHOLDER: &str = "A name of someone you share with, or an e-mail address…";

/// An invitation by the address typed, when it is one (nobody is found by
/// it unless they are someone one shares with: the answer is the same
/// whether it has an account or not).
#[component]
fn InviteAddress(
    q: RwSignal<String>,
    found: RwSignal<Vec<PublicUser>>,
    busy: RwSignal<bool>,
    err: RwSignal<Option<String>>,
    on_invite: Callback<String>,
) -> impl IntoView {
    let address = move || {
        let a = notekpr_core::invitation::normalize_email(&q.get())?;
        let known = found.with(|f| {
            f.iter().any(|u| {
                u.email
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(&a))
            })
        });
        (!known).then_some(a)
    };
    move || {
        address().map(|a| {
            let a2 = a.clone();
            view! {
                <div class="person invite-address">
                    <span class="avatar"><Icon name="users"/></span>
                    <div class="grow">
                        <div>{a.clone()}</div>
                        <div class="muted small">"They'll get an invitation to accept — with an account here, or once they have one."</div>
                    </div>
                    <button class="btn small primary" disabled=move || busy.get() on:click=move |_| {
                        busy.set(true);
                        err.set(None);
                        on_invite.run(a2.clone());
                    }>"Invite"</button>
                </div>
            }
        })
    }
}

/// Invitations to this vault (or, with `note`, to that note) not done
/// yet: waiting for an answer (declined ones look the same), or accepted,
/// while an owner's app adds them.
#[component]
fn Invited(vault: String, note: Option<String>) -> impl IntoView {
    let ui = ui();
    let (v, n) = (StoredValue::new(vault), StoredValue::new(note));
    let list = Signal::derive(move || {
        ui.invitations.with(|l| {
            l.sent
                .iter()
                .filter(|i| i.vault_id == v.get_value() && i.object_id == n.get_value())
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    view! {
        <Show when=move || !list.with(Vec::is_empty)>
            <h3>"Invited"</h3>
            <div class="people invited">
                {move || list.get().into_iter().map(|inv| {
                    let label = inv.user.as_ref().map(|u| u.display_name.clone()).or(inv.email.clone()).unwrap_or_default();
                    let changed = step(|c| state::key_changed(c, &inv));
                    let status = match (&inv.accepted, changed) {
                        (Some(_), true) => "accepted",
                        (Some(_), false) => "accepted · adding them…",
                        (None, _) => "waiting for an answer",
                    };
                    let id = inv.id.clone();
                    let verify = changed.then(|| {
                        let user = inv.accepted.as_ref().map(|a| a.user.clone());
                        let fp = user.as_ref().and_then(actions::fingerprint).unwrap_or_default();
                        view! {
                            <div class="alert error small key-changed">{format!("Their encryption key changed since you last shared with them — they may have reset their account, or someone is intercepting. Compare this fingerprint with them: {fp}")}</div>
                            <button class="btn small verify-key" on:click=move |_| {
                                let user = user.clone();
                                leptos::task::spawn_local(async move {
                                    if let Some(u) = &user {
                                        actions::trust_key(u).await;
                                    }
                                    state::complete_invitations().await;
                                });
                            }>"I verified it"</button>
                        }
                    });
                    view! {
                        <div class="person invitation" class:accepted=inv.accepted.is_some()>
                            {avatar(&label, &inv.id)}
                            <div class="grow">
                                <div>{label.clone()}</div>
                                <div class="muted small">{format!("{} · {status}", role_words(&inv.role))}</div>
                                {verify}
                            </div>
                            <button class="icon-btn cancel-invitation" title="Cancel the invitation" aria-label=format!("Cancel the invitation of {label}") on:click=move |_| {
                                let (v, id) = (v.get_value(), id.clone());
                                leptos::task::spawn_local(async move { actions::cancel_invitation(&v, &id).await });
                            }><Icon name="x"/></button>
                        </div>
                    }
                }).collect_view()}
            </div>
        </Show>
    }
}

/// A role as invitations say it.
pub(crate) fn role_words(role: &Role) -> &'static str {
    match role {
        Role::Owner => "Owner",
        Role::Admin => "Admin",
        Role::Editor => "Can edit",
        Role::Viewer => "Can view",
        Role::Other(_) => "A newer role",
    }
}

/// Share a single note with people outside its vault.
#[component]
fn ShareNote(vault: String, note: String) -> impl IntoView {
    let ui = ui();
    let shares = RwSignal::new(Vec::<ObjectShareInfo>::new());
    let members = RwSignal::new(Vec::<MemberInfo>::new());
    let q = RwSignal::new(String::new());
    let found = RwSignal::new(Vec::<PublicUser>::new());
    let role = RwSignal::new(Role::Editor);
    let err = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let with_comments = RwSignal::new(true);
    let has_comments = step(|c| !state::comment_threads(c, &vault, &note).is_empty());
    let timer = StoredValue::new(None::<i32>);
    let (v, n) = (vault.clone(), note.clone());
    Effect::new(move |_| {
        ui.shares_rev.get();
        let (v, n) = (v.clone(), n.clone());
        leptos::task::spawn_local(async move {
            match api::get::<Vec<ObjectShareInfo>>(&format!("/vaults/{v}/objects/{n}/shares")).await
            {
                Ok(l) => {
                    step(|c| {
                        for x in &l {
                            c.users.insert(x.user.id.clone(), x.user.clone());
                        }
                    });
                    shares.set(l);
                }
                Err(e) => err.set(Some(e.message)),
            }
            if let Ok(m) = api::get::<Vec<MemberInfo>>(&format!("/vaults/{v}/members")).await {
                members.set(m);
            }
        });
    });
    let (title, vname) = step(|c| (c.note_title(&vault, &note), c.vault_name(&vault)));
    let title = title.unwrap_or_else(|| "this note".into());
    let (vs, ns) = (vault.clone(), note.clone());
    let (vr, nr) = (vault.clone(), note.clone());
    let vw = vault.clone();
    let others = move || members.get().len().saturating_sub(1);
    view! {
        <Dialog title=format!("Share “{title}”") wide=true>
            {move || err.get().map(|e| view! { <div class="alert error">{e}</div> })}
            <p class="muted small">{format!("Only this note is shared — not the rest of “{vname}”, its other notes or attached files.")}</p>
            <div class="share-add">
                <input class="input grow" placeholder=INVITE_PLACEHOLDER prop:value=move || q.get()
                    on:input=move |ev| search_people(event_target_value(&ev), q, found, timer)/>
                <select class="input" on:change=move |ev| role.set(if event_target_value(&ev) == "viewer" { Role::Viewer } else { Role::Editor })>
                    <option value="editor">"Can edit"</option>
                    <option value="viewer">"Can view"</option>
                </select>
            </div>
            {has_comments.then(|| view! {
                <label class="check share-comments">
                    <input type="checkbox" prop:checked=move || with_comments.get()
                        on:change=move |ev| with_comments.set(event_target_checked(&ev))/>
                    <span>"Include the comments written so far"
                        <span class="muted small">" — for everyone this note is shared with. Otherwise they see only comments written from now on."</span></span>
                </label>
            })}
            <div class="found">
                {move || {
                    let taken = |u: &PublicUser| shares.get().iter().any(|s| s.user.id == u.id) || members.get().iter().any(|m| m.user.id == u.id);
                    found.get().into_iter().filter(|u| !taken(u)).map(|u| {
                        let (v, n) = (vs.clone(), ns.clone());
                        let u2 = u.clone();
                        let fp = actions::fingerprint(&u);
                        let pin = actions::pin_status(&u);
                        let agent = u.kind == PrincipalKind::Agent;
                        let no_key = agent && u.account_key.is_none();
                        view! {
                            <div class="person">
                                {avatar(&u.display_name, &u.id)}
                                <div class="grow">
                                    <div>{u.display_name.clone()}{agent.then(|| view! { <span class="tag-agent">"agent"</span> })}</div>
                                    <div class="muted small">{u.email.clone().unwrap_or_default()}</div>
                                    {fp.map(|f| view! { <div class="fp" title="Key fingerprint — compare it with the person to be sure the key is really theirs">{f}</div> })}
                                    {(pin == Some(PinStatus::Changed)).then(|| view! { <div class="alert error small">"This person's key changed since you last shared with them. Verify the fingerprint before sharing."</div> })}
                                    {no_key.then(|| view! { <div class="muted small">"Hasn't set up encryption yet — it can have the note once it has."</div> })}
                                </div>
                                {(pin == Some(PinStatus::Changed)).then(|| { let u3 = u.clone(); view! {
                                    <button class="btn small" on:click=move |_| { let u3 = u3.clone(); leptos::task::spawn_local(async move { actions::trust_key(&u3).await; state::success("New key trusted."); }); }>"I verified it"</button>
                                }})}
                                // People are invited; one's own agents get it at once.
                                <button class="btn small primary" disabled=move || busy.get() || no_key on:click=move |_| {
                                    busy.set(true);
                                    err.set(None);
                                    let (v, n, u, r) = (v.clone(), n.clone(), u2.clone(), role.get_untracked());
                                    let cm = with_comments.get_untracked();
                                    leptos::task::spawn_local(async move {
                                        let done = if agent {
                                            actions::share_note(&v, &n, &u, r, cm).await
                                        } else {
                                            actions::invite(&v, Some(&n), &actions::InviteTo::User(u), r, cm).await
                                        };
                                        match done {
                                            Ok(()) => { q.set(String::new()); found.set(vec![]); }
                                            Err(e) => err.set(Some(e)),
                                        }
                                        busy.set(false);
                                    });
                                }>{if agent { "Share" } else { "Invite" }}</button>
                            </div>
                        }
                    }).collect_view()
                }}
                <InviteAddress q=q found=found busy=busy err=err on_invite=Callback::new({
                    let (v, n) = (vault.clone(), note.clone());
                    move |a: String| {
                        let (v, n, r) = (v.clone(), n.clone(), role.get_untracked());
                        let cm = with_comments.get_untracked();
                        leptos::task::spawn_local(async move {
                            match actions::invite(&v, Some(&n), &actions::InviteTo::Email(a), r, cm).await {
                                Ok(()) => { q.set(String::new()); found.set(vec![]); }
                                Err(e) => err.set(Some(e)),
                            }
                            busy.set(false);
                        });
                    }
                })/>
            </div>
            <Invited vault=vault.clone() note=Some(note.clone())/>
            <h3>"People with access to this note"</h3>
            <div class="people">
                {move || shares.get().is_empty().then(|| view! { <p class="muted small">"Not shared with anyone outside the vault yet."</p> })}
                {move || shares.get().into_iter().map(|sh| {
                    let (v, n, uid) = (vr.clone(), nr.clone(), sh.user.id.clone());
                    let (v2, n2, uid2) = (vr.clone(), nr.clone(), sh.user.id.clone());
                    let fp = actions::fingerprint(&sh.user);
                    // Left without the note's current key because their key
                    // changed: once verified, sharing again gives it.
                    let changed = !sh.has_current_key && actions::pin_status(&sh.user) == Some(PinStatus::Changed);
                    let verify = changed.then(|| {
                        let (v, n, u, r) = (vr.clone(), nr.clone(), sh.user.clone(), sh.role.clone());
                        move |_| {
                            let (v, n, u, r) = (v.clone(), n.clone(), u.clone(), r.clone());
                            leptos::task::spawn_local(async move {
                                actions::trust_key(&u).await;
                                if let Err(e) = actions::share_note(&v, &n, &u, r, false).await {
                                    err.set(Some(e));
                                }
                                ui.shares_rev.update(|x| *x += 1);
                            });
                        }
                    });
                    view! {
                        <div class="person">
                            {avatar(&sh.user.display_name, &sh.user.id)}
                            <div class="grow">
                                <div>{sh.user.display_name.clone()}{(sh.user.kind == PrincipalKind::Agent).then(|| view! { <span class="tag-agent">"agent"</span> })}</div>
                                <div class="muted small">{sh.user.email.clone().unwrap_or_default()}{(!sh.has_current_key).then_some(" · waiting for the new key")}</div>
                                {fp.map(|f| view! { <div class="fp">{f}</div> })}
                                {changed.then(|| view! { <div class="alert error small key-changed">"Their encryption key changed — for example, they reset their account, or someone is intercepting. Until you've compared fingerprints with them, they don't get the note's new key."</div> })}
                            </div>
                            {verify.map(|f| view! { <button class="btn small verify-key" on:click=f>"I verified it"</button> })}
                            <select class="input small" on:change=move |ev| {
                                let r = if event_target_value(&ev) == "viewer" { Role::Viewer } else { Role::Editor };
                                let (v, n, u) = (v.clone(), n.clone(), uid.clone());
                                leptos::task::spawn_local(async move {
                                    match actions::set_note_share_role(&v, &n, &u, r).await {
                                        Ok(()) => ui.shares_rev.update(|x| *x += 1),
                                        Err(e) => err.set(Some(e)),
                                    }
                                });
                            }>
                                <option value="editor" selected=sh.role == Role::Editor>"Can edit"</option>
                                <option value="viewer" selected=sh.role == Role::Viewer>"Can view"</option>
                                {other_role(&sh.role)}
                            </select>
                            <button class="icon-btn" title="Stop sharing with this person (renews the note's key)" aria-label="Stop sharing with this person (renews the note's key)" on:click=move |_| {
                                let (v, n, u) = (v2.clone(), n2.clone(), uid2.clone());
                                leptos::task::spawn_local(async move {
                                    let asked = ask::confirm("Stop sharing this note with this person?")
                                        .text("They keep anything they already downloaded, but can't read anything new.")
                                        .button("Stop sharing")
                                        .danger();
                                    if !asked.await {
                                        return;
                                    }
                                    match actions::unshare_note(&v, &n, &u).await {
                                        Ok(()) => state::success("Stopped sharing and renewed the note's key."),
                                        Err(e) => err.set(Some(e)),
                                    }
                                });
                            }><Icon name="x"/></button>
                        </div>
                    }
                }).collect_view()}
            </div>
            <PublicLink vault=vault.clone() note=note.clone()
                outside_editor=Signal::derive(move || shares.get().iter().any(|s| s.role == Role::Editor))/>
            <div class="share-vault-hint">
                <span class="muted small">{move || match others() {
                    0 => "Nobody else is in this vault.".to_string(),
                    1 => "1 other person in this vault can open it too.".to_string(),
                    k => format!("{k} other people in this vault can open it too."),
                }}</span>
                <button class="btn ghost small" on:click=move |_| ui.modal.set(Some(Modal::Share(vw.clone())))><Icon name="users"/>" Share the whole vault…"</button>
            </div>
            <p class="muted small"><Icon name="shield"/>" The note gets its own key, sent encrypted to each person's own key once they accept your invitation — the server can't read it. Removing someone renews the note's key."</p>
        </Dialog>
    }
}

/// A note's public link (docs/protocol.md §5.7), in its Share dialog:
/// make it, copy it (whoever made it), turn it off (any owner).
#[component]
fn PublicLink(vault: String, note: String, outside_editor: Signal<bool>) -> impl IntoView {
    let ui = ui();
    if !state::public::offered() {
        return ().into_any();
    }
    let busy = RwSignal::new(false);
    let err = RwSignal::new(None::<String>);
    let (v, n) = (vault.clone(), note.clone());
    let link = Memo::new(move |_| {
        ui.public_rev.get();
        step(|c| {
            let l = state::public::link_of(c, &v, &n)?;
            let maker = c
                .users
                .get(&l.created_by)
                .map(|u| u.display_name.clone())
                .unwrap_or_else(|| "another owner".into());
            Some((state::public::address(c, &v, &n), maker))
        })
    });
    let title = step(|c| c.note_title(&vault, &note)).unwrap_or_else(|| "this note".into());
    let (vm, nm) = (vault.clone(), note.clone());
    let make = move |_| {
        let (v, n, t) = (vm.clone(), nm.clone(), title.clone());
        leptos::task::spawn_local(async move {
            let asked = ask::confirm(format!("Make “{t}” public?"))
                .text("Anyone you give its link to can read it — and pass the link on — without an account: its name, its text and the pictures and files it shows. Never its comments, its history or anything else of the vault. Your apps keep its page up to date while one of them is open.")
                .button("Make public");
            if !asked.await {
                return;
            }
            busy.set(true);
            err.set(None);
            match state::public::make_public(&v, &n).await {
                Ok(address) => {
                    util::copy_to_clipboard(&address);
                    state::success("Public — its link is copied.");
                }
                Err(e) => err.set(Some(e)),
            }
            busy.set(false);
        });
    };
    let (vo, no) = (vault.clone(), note.clone());
    let off = move |_| {
        let (v, n) = (vo.clone(), no.clone());
        leptos::task::spawn_local(async move {
            let asked = ask::confirm("Turn this note's public link off?")
                .text("The link stops working for everyone at once. Making the note public again gives it a new link.")
                .button("Turn off")
                .danger();
            if !asked.await {
                return;
            }
            busy.set(true);
            err.set(None);
            match state::public::turn_off(&v, &n).await {
                Ok(()) => state::success("The public link is off."),
                Err(e) => err.set(Some(e)),
            }
            busy.set(false);
        });
    };
    view! {
        <div class="public-link">
            <h3><Icon name="globe"/>" Public link"</h3>
            {move || err.get().map(|e| view! { <div class="alert error small">{e}</div> })}
            {move || match link.get() {
                None => view! {
                    <p class="muted small">"Anyone with the link can read this note, without an account. Comments, history and the rest of the vault stay private."</p>
                    {move || outside_editor.get().then(|| view! {
                        <p class="muted small">"It is shared on its own with someone who can edit it: make them a viewer first, so they can't put the vault's other files on its public page."</p>
                    })}
                    <button class="btn small make-public" disabled=move || busy.get() || outside_editor.get()
                        on:click=make.clone()><Icon name="globe"/>" Make public…"</button>
                }.into_any(),
                Some((address, maker)) => view! {
                    {match address {
                        Some(a) => {
                            let a2 = a.clone();
                            view! {
                                <div class="public-link-row">
                                    <input class="input grow public-address" readonly prop:value=a
                                        on:focus=|ev| { if let Some(i) = ev.target().and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(t).ok()) { i.select(); } }/>
                                    <button class="btn small primary" on:click=move |_| {
                                        util::copy_to_clipboard(&a2);
                                        state::success("Link copied.");
                                    }><Icon name="link"/>" Copy link"</button>
                                </div>
                                <p class="muted small">"Anyone with it can read the note. Its page follows the note — whoever changes it — while one of your apps is open."</p>
                            }.into_any()
                        }
                        None => view! {
                            <p class="muted small">{format!("Public: {maker} made its link. Only their apps have the link and keep its page up to date.")}</p>
                        }.into_any(),
                    }}
                    <button class="btn small danger turn-off-public" disabled=move || busy.get() on:click=off.clone()>"Turn off"</button>
                }.into_any(),
            }}
        </div>
    }
    .into_any()
}

/// An emoji standing for each group of the picker, to jump to it.
const GROUP_ICONS: [&str; 9] = ["😀", "👋", "🐻", "🍔", "✈️", "⚽", "💡", "🔣", "🏁"];

/// Every emoji, by group, as buttons (made once: it is the same each time).
fn all_emoji_html() -> &'static str {
    static HTML: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HTML.get_or_init(|| {
        let mut out = String::new();
        for (i, g) in emoji::groups().iter().enumerate() {
            out.push_str(&format!(
                "<div class=\"emoji-group-name\" data-group=\"{i}\">{}</div><div class=\"emoji-grid\">",
                g.name.replace('&', "&amp;")
            ));
            out.push_str(&emoji::buttons_html(
                g.emoji.iter().map(|e| (e.emoji, Some(e.name))),
            ));
            out.push_str("</div>");
        }
        out
    })
}

/// What was typed into the search box, when it is to be used as the icon
/// itself: an emoji pasted or typed there (anything but plain letters), or
/// a few letters no emoji is called by.
fn typed_icon(query: &str, found_any: bool) -> Option<String> {
    let t = query.trim();
    let own = !t.is_ascii() || !found_any;
    notekpr_core::doc::clean_icon(t)
        .ok()
        .flatten()
        .filter(|_| own)
}

/// Pick an icon: any emoji — searched for by name, by group, the recent
/// ones first —, one typed or pasted, or none: `on_pick` gets the emoji, or
/// "" to remove the icon. `children` (pictures) go above the emoji.
#[component]
fn EmojiPicker(
    #[prop(into)] removable: Signal<bool>,
    on_pick: Callback<String>,
    /// The search box takes the focus.
    #[prop(optional)]
    autofocus: bool,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    use wasm_bindgen::JsCast;
    let ui = ui();
    let query = RwSignal::new(String::new());
    let pick = move |e: String| {
        if !e.is_empty() {
            step(|c| state::used_icon(c, &e));
        }
        on_pick.run(e);
    };
    let recent = Memo::new(move |_| {
        ui.prefs_rev.track();
        step(|c| c.prefs.recent_icons.clone())
    });
    let found = Memo::new(move |_| query.with(|q| emoji::search(q)));
    let typed = Memo::new(move |_| {
        let any = found.with(|f| !f.is_empty());
        query.with(|q| typed_icon(q, any))
    });
    let searching = Memo::new(move |_| query.with(|q| !q.trim().is_empty()));
    let scroll = NodeRef::<html::Div>::new();
    // One handler for every emoji button inside.
    let on_click = move |ev: leptos::ev::MouseEvent| {
        let button = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.closest("[data-e]").ok().flatten());
        if let Some(e) = button.and_then(|b| b.get_attribute("data-e")) {
            pick(e);
        }
    };
    let jump = move |i: usize| {
        let Some(s) = scroll.get() else { return };
        let top = match s.query_selector(&format!("[data-group='{i}']")) {
            Ok(Some(h)) if i > 0 => h
                .dyn_into::<web_sys::HtmlElement>()
                .map_or(0, |h| h.offset_top()),
            _ => 0,
        };
        s.set_scroll_top(top);
    };
    let enter = move |ev: web_sys::KeyboardEvent| {
        if ev.key() != "Enter" {
            return;
        }
        ev.prevent_default();
        let first = found.with_untracked(|f| f.first().map(|e| e.emoji.to_string()));
        if let Some(e) = typed.get_untracked().or(first) {
            pick(e);
        }
    };
    let input = NodeRef::<html::Input>::new();
    if autofocus {
        Effect::new(move |_| {
            if let Some(i) = input.get() {
                focus_on_mount(i.into());
            }
        });
    }
    view! {
        <div class="grow emoji-picker">
            <div class="row emoji-top">
                <input class="input grow emoji-search" type="search" autocomplete="off" node_ref=input
                    placeholder="Search, or type or paste any emoji" aria-label="Search for an emoji, or type or paste any"
                    prop:value=move || query.get() on:input=move |ev| query.set(event_target_value(&ev)) on:keydown=enter/>
                <Show when=move || removable.get()>
                    <button type="button" class="btn icon-remove" on:click=move |_| on_pick.run(String::new())>"Remove"</button>
                </Show>
            </div>
            {children.map(|c| c())}
            <Show when=move || !searching.get()>
                <div class="emoji-groups" role="group" aria-label="Groups">
                    {emoji::groups().iter().zip(GROUP_ICONS).enumerate().map(|(i, (g, e))| view! {
                        <button type="button" class="emoji-group-btn" title=g.name aria-label=g.name on:click=move |_| jump(i)>{e}</button>
                    }).collect_view()}
                </div>
            </Show>
            <div class="emoji-scroll" node_ref=scroll on:click=on_click>
                {move || if searching.get() {
                    let use_typed = typed.get().map(|t| {
                        let t2 = t.clone();
                        view! {
                            <button type="button" class="btn emoji-use" on:click=move |_| pick(t2.clone())>
                                "Use " <span class="emoji-use-icon">{t}</span>
                            </button>
                        }
                    });
                    let html = found.with(|f| emoji::buttons_html(f.iter().map(|e| (e.emoji, Some(e.name)))));
                    let none = found.with(Vec::is_empty) && use_typed.is_none();
                    view! {
                        {use_typed}
                        <div class="emoji-grid" inner_html=html></div>
                        {none.then(|| view! { <p class="muted small emoji-none">"No emoji is called that. Paste or type one to use it."</p> })}
                    }.into_any()
                } else {
                    let recent = recent.get();
                    let recent = (!recent.is_empty()).then(|| {
                        let html = emoji::buttons_html(recent.iter().map(|e| (e.as_str(), emoji::name_of(e))));
                        view! {
                            <div class="emoji-group-name">"Recent"</div>
                            <div class="emoji-grid emoji-recent" inner_html=html></div>
                        }
                    });
                    view! {
                        {recent}
                        <div inner_html=all_emoji_html()></div>
                    }.into_any()
                }}
            </div>
        </div>
    }
}

/// The vault's icon: an emoji, or a picture made from an uploaded image.
#[component]
fn VaultIconPicker(vault: String) -> impl IntoView {
    let ui = ui();
    let vid = StoredValue::new(vault);
    let current = Memo::new(move |_| {
        ui.vaults
            .get()
            .into_iter()
            .find(|v| v.id == vid.get_value())
    });
    let busy = RwSignal::new(false);
    let set = move |icon: String| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            actions::set_vault_icon(&vid.get_value(), &icon).await;
            busy.set(false);
        });
    };
    let upload = move |file: web_sys::File| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            actions::set_vault_picture(&vid.get_value(), file).await;
            busy.set(false);
        });
    };
    let recent = move |p: Picture| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            actions::set_vault_picture_to(&vid.get_value(), p).await;
            busy.set(false);
        });
    };
    let removable = Signal::derive(move || {
        current
            .get()
            .is_some_and(|v| v.icon.is_some() || v.picture.is_some())
    });
    view! {
        <div class="icon-pick">
            <div class="icon-now">{move || super::vault_icon(current.get().as_ref())}</div>
            <EmojiPicker removable=removable on_pick=Callback::new(set)>
                <PictureChoice on_picture=Callback::new(recent) on_file=Callback::new(upload) busy=busy/>
            </EmojiPicker>
        </div>
    }
}

/// Pictures as an icon: the ones given to notes and folders lately, and a
/// new one from an image file.
#[component]
fn PictureChoice(
    on_picture: Callback<Picture>,
    on_file: Callback<web_sys::File>,
    #[prop(into)] busy: Signal<bool>,
) -> impl IntoView {
    let ui = ui();
    let recent = Memo::new(move |_| {
        ui.prefs_rev.track();
        ui.tree_rev.track();
        step(|c| state::recent_pictures(c))
    });
    let upload = move |ev: leptos::ev::Event| {
        let input: web_sys::HtmlInputElement = event_target(&ev);
        let file = input.files().and_then(|l| l.get(0));
        // The same file can be chosen again.
        input.set_value("");
        if let Some(file) = file {
            on_file.run(file);
        }
    };
    view! {
        <div class="picture-choice" role="group" aria-label="Pictures">
            {move || recent.get().into_iter().map(|p| {
                let src = p.data_url();
                view! {
                    <button type="button" class="emoji-btn pic-btn" title="Use this picture" aria-label="A recent picture"
                        disabled=move || busy.get() on:click=move |_| on_picture.run(p.clone())>
                        <img src=src alt=""/>
                    </button>
                }
            }).collect_view()}
            <label class="btn" class:disabled=move || busy.get()>
                <Icon name="image"/>" Upload picture…"
                <input type="file" class="picture-input" accept="image/*" on:change=upload/>
            </label>
        </div>
    }
}

/// A note's or folder's icon: an emoji, or a picture.
#[component]
fn EntryIconDialog(vault: String, id: Option<String>, path: String, folder: bool) -> impl IntoView {
    let ui = ui();
    let name = if folder {
        notekpr_core::paths::file_name(&path).to_string()
    } else {
        notekpr_core::paths::title(&path).to_string()
    };
    let target = StoredValue::new((vault, id, path));
    let current = Memo::new(move |_| {
        ui.tree_rev.get();
        let (v, id, _) = target.get_value();
        id.and_then(|id| step(|c| c.entry(&v, &id)))
            .as_ref()
            .and_then(state::EntryIcon::of)
    });
    let pick = move |icon: String| {
        let (v, id, path) = target.get_value();
        actions::set_entry_icon(&v, id.as_deref(), &path, &icon);
        // Also when it is the same one again (an error says why it isn't).
        if notekpr_core::doc::clean_icon(&icon).is_ok() {
            ui.modal.set(None);
        }
    };
    let busy = RwSignal::new(false);
    let use_picture = move |p: Picture| {
        let (v, id, path) = target.get_value();
        actions::set_entry_picture(&v, id.as_deref(), &path, &p);
        ui.modal.set(None);
    };
    let upload = move |file: web_sys::File| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            match actions::picture_from(&file, Picture::ENTRY).await {
                Ok(p) => use_picture(p),
                Err(e) => state::error(e),
            }
            busy.set(false);
        });
    };
    let fallback = if folder { "folder" } else { "file" };
    view! {
        <Dialog title=format!("Icon for “{name}”")>
            <div class="icon-pick">
                <div class="icon-now">{move || super::entry_icon(current.get(), fallback)}</div>
                <EmojiPicker removable=Signal::derive(move || current.get().is_some()) on_pick=Callback::new(pick) autofocus=true>
                    <PictureChoice on_picture=Callback::new(use_picture) on_file=Callback::new(upload) busy=busy/>
                </EmojiPicker>
            </div>
        </Dialog>
    }
}

/// The vault's id and the room it takes. For more, people give the id to
/// their server's administrator, who sees ids, owners and sizes — never
/// names or content.
#[component]
fn VaultStorage(vault: String, admin: bool) -> impl IntoView {
    let ui = ui();
    let info = RwSignal::new(step(|c| c.vault_infos.get(&vault).cloned()));
    // Fresh numbers: the list's are from when it was loaded.
    {
        let v = vault.clone();
        leptos::task::spawn_local(async move {
            if let Ok(i) = api::get::<VaultInfo>(&format!("/vaults/{v}")).await {
                info.set(Some(i));
            }
        });
    }
    let full = {
        let v = vault.clone();
        Memo::new(move |_| ui.full.with(|f| f.contains(&v)))
    };
    let limited = Memo::new(move |_| {
        info.with(|i| {
            i.as_ref()
                .is_some_and(|i| i.storage_limit_mb != Limit::Unlimited)
        })
    });
    let id = vault.clone();
    view! {
        <div class="vault-storage">
            <div class="vault-id-row">
                <span class="muted small">"Vault id"</span>
                <code class="vault-id">{vault.clone()}</code>
                <button class="btn small ghost copy-vault-id" title="Copy the vault id"
                    on:click=move |_| { util::copy_to_clipboard(&id); state::success("Vault id copied."); }>
                    <Icon name="copy"/>" Copy"</button>
            </div>
            {move || info.get().map(|i| {
                let used = util::human_bytes(i.storage_bytes);
                match i.storage_limit_mb.max() {
                    None => view! { <p class="storage-use small">{format!("Uses {used}.")}</p> }.into_any(),
                    Some(mb) => {
                        let limit = mb.saturating_mul(MIB);
                        let pct = if i.storage_bytes >= limit { 100.0 } else { i.storage_bytes as f64 * 100.0 / limit as f64 };
                        view! {
                            <p class="storage-use small">{format!("Uses {used} of {}.", util::human_bytes(limit))}</p>
                            <div class="meter" class:full=move || { full.get() || pct >= 100.0 }>
                                <div class="meter-fill" style=format!("width: {pct:.1}%")></div></div>
                        }.into_any()
                    }
                }
            })}
            {move || if full.get() {
                let wait = crate::desktop::in_here();
                Some(if admin {
                    format!("It is full: edits wait {wait} until it has room. Delete things in it for good (empty its trash), or ask your server's administrator to raise its limit — give them the vault id.")
                } else {
                    format!("It is full: edits wait {wait} until it has room. Ask its owner to delete something in it for good, or your server's administrator to raise its limit — give them the vault id.")
                })
            } else if limited.get() {
                Some("For more room, give your server's administrator the vault id: they find the vault by it (they never see its name or what's in it).".to_string())
            } else {
                None
            }.map(|t| view! { <p class="muted small storage-help">{t}</p> })}
        </div>
    }
}

#[component]
fn VaultSettings(vault: String) -> impl IntoView {
    let ui = ui();
    let (name, owner, owners, admin, archived, epoch) = step(|c| {
        (
            c.vault_name(&vault),
            c.is_owner(&vault),
            c.owner_count(&vault),
            c.can_administer(&vault),
            c.vault_infos.get(&vault).is_some_and(|i| i.archived),
            c.replicas
                .get(&vault)
                .and_then(|r| r.keyring.current_epoch())
                .unwrap_or(0),
        )
    });
    let name = RwSignal::new(name);
    let audit = RwSignal::new(Vec::<AuditEntry>::new());
    let show_audit = RwSignal::new(false);
    let (v1, v2, v3, v4, v5, v6, v7, v8) = (
        vault.clone(),
        vault.clone(),
        vault.clone(),
        vault.clone(),
        vault.clone(),
        vault.clone(),
        vault.clone(),
        vault.clone(),
    );
    let (v9, va) = (vault.clone(), vault.clone());
    view! {
        <Dialog title="Vault settings" wide=true>
            <VaultStorage vault=vault.clone() admin=admin/>
            <Show when=move || owner fallback=|| view! { <p class="muted">"Only the owner can change this vault's settings."</p> }>
                {
                    let v1 = v1.clone();
                    let vi = v1.clone();
                    view! {
                        <form class="row" on:submit=move |ev| {
                            ev.prevent_default();
                            let (v, n) = (v1.clone(), name.get_untracked());
                            leptos::task::spawn_local(async move { if actions::rename_vault(&v, &n).await { state::success("Renamed."); } });
                        }>
                            <input class="input grow" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))/>
                            <button class="btn" type="submit">"Rename"</button>
                        </form>
                        <VaultIconPicker vault=vi/>
                    }
                }
                {
                    let v = v9.clone();
                    let on = move || {
                        ui.vaults.track();
                        step(|c| c.vault_infos.get(&v).is_some_and(|i| i.viewers_comment))
                    };
                    let v = v9.clone();
                    view! {
                        <label class="check viewers-comment">
                            <input type="checkbox" prop:checked=on
                                on:change=move |ev| {
                                    let (v, on) = (v.clone(), event_target_checked(&ev));
                                    leptos::task::spawn_local(async move { actions::set_viewers_comment(&v, on).await });
                                }/>
                            <span>"Viewers can comment"<span class="muted small">" — on notes they can read (also people a note is shared with to view)"</span></span>
                        </label>
                    }
                }
            </Show>
            <div class="settings-grid">
                <button class="btn" on:click=move |_| { let v = v2.clone(); leptos::task::spawn_local(async move { actions::export_vault(&v).await }); }>
                    <Icon name="download"/>" Export as Markdown (.zip)"</button>
                <Show when=move || state::step(|c| c.can_write(&v3))>
                    {
                        let v = v4.clone();
                        view! { <button class="btn" on:click=move |_| ui.modal.set(Some(Modal::Import(v.clone())))><Icon name="upload"/>" Import notes"</button> }
                    }
                </Show>
                <Show when=move || owner>
                    {
                        let (v5, v6, v7) = (v5.clone(), v6.clone(), v7.clone());
                        view! {
                            <button class="btn" on:click=move |_| ui.modal.set(Some(Modal::Share(v5.clone())))><Icon name="share"/>" People & sharing"</button>
                            <button class="btn" on:click=move |_| {
                                let v = v6.clone();
                                leptos::task::spawn_local(async move { if actions::rotate_keys(&v).await { state::success("Vault key rotated."); } });
                            }><Icon name="key"/>" Rotate encryption key"</button>
                            <button class="btn" on:click={ let v7 = v7.clone(); move |_| { let v = v7.clone(); leptos::task::spawn_local(async move { actions::set_archived(&v, !archived).await; }); ui.modal.set(None); } }>
                                <Icon name="archive"/>{if archived { " Unarchive" } else { " Archive" }}</button>
                        }
                    }
                </Show>
                <Show when=move || admin>
                    {
                        let va = va.clone();
                        view! {
                            <button class="btn activity-log" on:click={
                                let v = va.clone();
                                move |_| {
                                    show_audit.set(true);
                                    let v = v.clone();
                                    leptos::task::spawn_local(async move { if let Ok(a) = api::get(&format!("/vaults/{v}/audit")).await { audit.set(a); } });
                                }
                            }><Icon name="history"/>" Activity log"</button>
                        }
                    }
                </Show>
            </div>
            <p class="muted small">{format!("Key epoch {epoch}. Content is encrypted with XChaCha20-Poly1305; the key is shared with members via HPKE (X25519).")}</p>
            <Show when=move || show_audit.get()>
                <div class="audit">
                    {move || audit.get().into_iter().map(|a| view! {
                        <div class="audit-row"><span class="muted small">{util::relative_time(a.at)}</span>
                            <span>{a.actor_name.clone().unwrap_or_default()}</span><code>{a.action.clone()}</code></div>
                    }).collect_view()}
                </div>
            </Show>
            <div class="danger-zone">
                {owner.then(|| {
                    let v = v8.clone();
                    let vname = state::step(|c| c.vault_name(&v8));
                    view! {
                        <button class="btn danger delete-vault" on:click=move |_| {
                            let (v, vname) = (v.clone(), vname.clone());
                            leptos::task::spawn_local(async move {
                                let typed = ask::input("Delete this vault?")
                                    .text(format!("This permanently deletes “{vname}” for everyone."))
                                    .label("Type the vault name to confirm")
                                    .must_be(vname.clone())
                                    .button("Delete vault")
                                    .danger()
                                    .await;
                                if typed.as_deref() == Some(vname.as_str()) {
                                    ui.modal.set(None);
                                    actions::delete_vault(&v).await;
                                }
                            });
                        }><Icon name="trash"/>" Delete vault"</button>
                    }
                })}
                // Anyone may leave; the last owner deletes the vault instead.
                {(!owner || owners > 1).then(|| {
                    let v = v8.clone();
                    view! {
                        <button class="btn danger leave-vault" on:click=move |_| {
                            let v = v.clone();
                            leptos::task::spawn_local(async move {
                                let asked = ask::confirm("Leave this vault?")
                                    .text("You'll lose access until someone shares it again.")
                                    .button("Leave vault")
                                    .danger();
                                if asked.await {
                                    ui.modal.set(None);
                                    actions::leave_vault(&v).await;
                                }
                            });
                        }><Icon name="logout"/>" Leave vault"</button>
                    }
                })}
            </div>
        </Dialog>
    }
}

// ------------------------------------------------------------------ history

#[component]
fn History(vault: String, note: String) -> impl IntoView {
    let ui = ui();
    let list = RwSignal::new(Vec::<SnapshotInfo>::new());
    let loading = RwSignal::new(true);
    let preview = RwSignal::new(None::<(String, String)>);
    // A drawing's versions are shown as pictures.
    let drawing = actions::is_drawing(&vault, &note);
    let drawn = RwSignal::new_local(None::<(String, notekpr_draw::scene::Scene, String)>);
    let (v, n) = (vault.clone(), note.clone());
    leptos::task::spawn_local(async move {
        step(state::flush_now);
        if let Ok(l) =
            api::get::<Vec<SnapshotInfo>>(&format!("/vaults/{v}/objects/{n}/snapshots")).await
        {
            list.set(l);
        }
        loading.set(false);
    });
    let (vp, np) = (vault.clone(), note.clone());
    let pick = move |id: String| {
        let (v, n) = (vp.clone(), np.clone());
        leptos::task::spawn_local(async move {
            match api::get::<Snapshot>(&format!("/vaults/{v}/objects/{n}/snapshots/{id}")).await {
                Ok(s) if drawing => {
                    let scene =
                        step(|c| c.replicas.get(&v).map(|r| r.decrypt_drawing_revision(&s)));
                    let Some(Ok(scene)) = scene else {
                        state::error("This version could not be decrypted.");
                        return;
                    };
                    if let Some(url) = crate::drawings::picture_url(&v, scene.clone()).await {
                        if let Some((_, _, old)) = drawn.get_untracked() {
                            let _ = web_sys::Url::revoke_object_url(&old);
                        }
                        preview.set(Some((s.id.clone(), String::new())));
                        drawn.set(Some((s.id, scene, url)));
                    }
                }
                Ok(s) => {
                    let text = step(|c| c.replicas.get(&v).map(|r| r.decrypt_revision(&s)));
                    match text {
                        Some(Ok(t)) => preview.set(Some((s.id, t))),
                        _ => state::error("This version could not be decrypted."),
                    }
                }
                Err(e) => state::error(e.message),
            }
        });
    };
    let (vr, nr) = (vault.clone(), note.clone());
    let writable = step(|c| state::can_write_note(c, &vault, &note));
    let vv = vault.clone();
    let names = move |uid: &str| {
        step(|c| match c.users.get(uid) {
            Some(u) => u.display_name.clone(),
            None if uid == c.user_id => "you".into(),
            None => "someone".into(),
        })
    };
    view! {
        <Dialog title="Version history" wide=true>
            <div class="history">
                <div class="h-list">
                    <Show when=move || loading.get()><div class="spinner"></div></Show>
                    <Show when=move || !loading.get() && list.get().is_empty()>
                        <p class="muted small">"No saved versions yet. Versions are stored automatically after editing sessions."</p>
                    </Show>
                    {move || list.get().into_iter().map(|s| {
                        let id = s.id.clone();
                        let id2 = s.id.clone();
                        let pick = pick.clone();
                        let who = names(&s.author_id);
                        view! {
                            <button class="h-item" class:sel=move || preview.get().is_some_and(|p| p.0 == id2) on:click=move |_| pick(id.clone())>
                                <div>{util::relative_time(s.created_at)}</div>
                                <div class="muted small">{format!("{} · {}", who, util::absolute_time(s.created_at))}</div>
                            </button>
                        }
                    }).collect_view()}
                </div>
                <div class="h-preview">
                    {move || match (preview.get(), drawn.get()) {
                        (None, _) => view! { <p class="muted">"Select a version to preview it."</p> }.into_any(),
                        (Some(_), Some((_, scene, url))) if drawing => {
                            let (v, n) = (vr.clone(), nr.clone());
                            let (s1, s2) = (scene.clone(), scene);
                            let name = step(|c| c.entry(&v, &n)).map(|e| e.title().to_string()).unwrap_or_default();
                            view! {
                                <div class="h-actions">
                                    {writable.then(|| view! {
                                        <button class="btn primary small" on:click=move |_| { actions::restore_drawing_revision(&v, &n, &s1); ui.modal.set(None); }>"Restore this version"</button>
                                    })}
                                    <button class="btn small" on:click=move |_| util::download(&format!("{name}.drawing"), "application/json", notekpr_draw::file::write_drawing(&s2).as_bytes())>"Download (.drawing)"</button>
                                </div>
                                <img class="h-drawing" src=url alt="This version of the drawing"/>
                            }.into_any()
                        }
                        (Some(_), _) if drawing => view! { <div class="spinner"></div> }.into_any(),
                        (Some((_, text)), _) => {
                            let vv = vv.clone();
                            let note = move |t: &str| knowledge::resolve_target(&vv, t, "");
                            let none = |_: &str| None;
                            let drawn = |c: &str| Some(crate::diagrams::drawing(c, crate::diagrams::View::History));
                            let html = render::to_html(&text, &render::Ctx { date_label: &crate::editor::date_label, diagram: &drawn, ..render::Ctx::new(&note, &none) });
                            let (v, n, t) = (vr.clone(), nr.clone(), text.clone());
                            view! {
                                <div class="h-actions">
                                    {writable.then(|| view! {
                                        <button class="btn primary small" on:click=move |_| { actions::restore_revision(&v, &n, &t); ui.modal.set(None); }>"Restore this version"</button>
                                    })}
                                    <button class="btn small" on:click={ let t = text.clone(); move |_| { util::copy_to_clipboard(&t); state::success("Copied."); } }>"Copy text"</button>
                                </div>
                                <article class="reading" inner_html=html></article>
                            }.into_any()
                        }
                    }}
                </div>
            </div>
        </Dialog>
    }
}

// ------------------------------------------------------------------ devices

#[component]
fn ApproveDevice(device: DeviceInfo) -> impl IntoView {
    let ui = ui();
    let (uid, account) = step(|c| (c.user_id.clone(), c.account.as_ref().map(|a| a.public())));
    // Once the account's apps use post-quantum keys (#77), a device set up
    // without a KEM key isn't approved: the account secret would be sealed
    // to it with X25519 alone.
    let refused: Option<String> = match step(state::pq::takes_kem) {
        Err(e) => Some(e),
        Ok(true) if device.kem_public.is_none() => Some(
            "This device was set up without post-quantum keys. Update notekpr there (or reload that browser), deny this request, and set it up again."
                .into(),
        ),
        Ok(_) => None,
    };
    let code = account
        .and_then(|a| {
            notekpr_core::engine::verification_code(
                &uid,
                &device.id,
                &device.enc_public,
                device.kem_public.as_deref(),
                &a,
            )
        })
        .filter(|_| refused.is_none())
        .unwrap_or_default();
    let can_approve = refused.is_none();
    let busy = RwSignal::new(false);
    let d1 = device.clone();
    let d2 = device.clone();
    view! {
        <Dialog title="Approve a new device">
            <p>{format!("“{}” wants to access your encrypted notes.", device.name)}</p>
            {match refused {
                Some(why) => view! { <p class="error">{why}</p> }.into_any(),
                None => view! {
                    <p>"Only approve it if this is your device and it shows exactly this code:"</p>
                    <div class="verify-code">{code}</div>
                }.into_any(),
            }}
            <p class="muted small">{format!("Requested {}", util::relative_time(device.created_at))}</p>
            <div class="row">
                <button class="btn primary" disabled=move || busy.get() || !can_approve on:click=move |_| {
                    busy.set(true);
                    let d = d1.clone();
                    leptos::task::spawn_local(async move {
                        let hybrid = match state::pq::published().await {
                            Ok(h) => h,
                            Err(e) => { state::error(e); busy.set(false); return; }
                        };
                        let req = step(|c| c.account.as_ref().map(|a| notekpr_core::engine::approve_device(a, &c.user_id, &d.id, &d.enc_public, d.kem_public.as_deref(), hybrid)));
                        match req {
                            Some(Ok(r)) => match api::post::<_, ()>(&format!("/devices/{}/activate", d.id), &r).await {
                                Ok(()) => { state::success("Device approved."); ui.modal.set(None); }
                                Err(e) => state::error(e.message),
                            },
                            _ => state::error("Could not prepare the approval."),
                        }
                        state::refresh_pending_devices().await;
                        busy.set(false);
                    });
                }>"Codes match — approve"</button>
                <button class="btn danger" on:click=move |_| {
                    let d = d2.clone();
                    leptos::task::spawn_local(async move {
                        let _ = api::delete(&format!("/devices/{}", d.id)).await;
                        state::refresh_pending_devices().await;
                        ui.modal.set(None);
                    });
                }>"Deny"</button>
            </div>
        </Dialog>
    }
}

// ------------------------------------------------------------------ misc

#[component]
fn Help() -> impl IntoView {
    let m = util::mod_key();
    let rows: Vec<(String, &str)> = vec![
        (
            format!("{m}+P (or {m}+O, or {m}+K outside the editor)"),
            "Jump to a note / create one",
        ),
        (format!("{m}+Shift+F"), "Search all notes"),
        (format!("{m}+Alt+N"), "New note"),
        ("Alt+Q".into(), "New quick note"),
        (
            "Alt+M".into(),
            "Comment on the selected text (also in the reading view)",
        ),
        ("@ (in a comment)".into(), "Mention someone in the vault"),
        (
            "@today, @tomorrow, @yesterday (in a note)".into(),
            "That day's date (or pick one from the @ menu)",
        ),
        (
            "Enter, ↓ or Tab (in the title)".into(),
            "Start writing the note",
        ),
        (format!("{m}+E"), "Toggle reading view"),
        (format!("{m}+\\"), "Toggle side panel"),
        (format!("{m}+G"), "Graph of the vault"),
        (format!("{m}+B / {m}+I"), "Bold / italic"),
        (format!("{m}+K (in editor)"), "Insert link"),
        (format!("{m}+`"), "Inline code"),
        (format!("{m}+Shift+`"), "Code block"),
        (format!("{m}+Shift+X / H"), "Strikethrough / highlight"),
        (
            format!("{m}+Shift+8 / 7 / 9 / ."),
            "Bullet / numbered / task list / quote",
        ),
        (format!("{m}+Alt+1…6, 0"), "Heading level / normal text"),
        (format!("{m}+Enter"), "Toggle checkbox"),
        (
            "Tab / Shift+Tab".into(),
            "Indent / outdent list item; next / previous table cell",
        ),
        (
            "Enter (in a table)".into(),
            "New row; on an empty row, end the table",
        ),
        (format!("{m}+Z / {m}+Shift+Z or {m}+Y"), "Undo / redo"),
        (format!("{m}+click a link"), "Follow it while editing"),
        ("[[".into(), "Link to another note"),
        ("#word".into(), "Add a tag"),
        (format!("{m}+/ (or ? outside the editor)"), "This help"),
    ];
    view! {
        <Dialog title="Keyboard shortcuts">
            <table class="keys">
                {rows.into_iter().map(|(k, d)| view! { <tr><td><kbd>{k}</kbd></td><td>{d}</td></tr> }).collect_view()}
            </table>
            <p class="muted small">"Vim keybindings can be enabled in Settings → Editor. In Vim's normal mode, Ctrl+O goes back to where the cursor was (then to the previous note) and Ctrl+I forward again; "{m}"+P still finds a note."</p>
        </Dialog>
    }
}

#[component]
fn RenameDialog(vault: String, id: String) -> impl IntoView {
    let ui = ui();
    let name = RwSignal::new(
        state::step(|c| c.entry(&vault, &id))
            .map(|e| e.title().to_string())
            .unwrap_or_default(),
    );
    view! {
        <Dialog title="Rename">
            <form class="stack" on:submit=move |ev| {
                ev.prevent_default();
                match actions::rename_entry(&vault, &id, &name.get_untracked()) { Ok(()) => ui.modal.set(None), Err(e) => state::error(e) }
            }>
                <input class="input" use:focus_on_mount prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))/>
                <button class="btn primary" type="submit">"Rename"</button>
            </form>
        </Dialog>
    }
}

#[component]
fn NewFolder(vault: String, parent: String) -> impl IntoView {
    let ui = ui();
    let name = RwSignal::new(String::new());
    let label = if parent.is_empty() {
        "New folder".to_string()
    } else {
        format!("New folder in {parent}")
    };
    view! {
        <Dialog title=label>
            <form class="stack" on:submit=move |ev| {
                ev.prevent_default();
                let n = name.get_untracked();
                if n.trim().is_empty() { return; }
                actions::create_folder(&vault, &notekpr_core::paths::join(&parent, n.trim()));
                ui.modal.set(None);
            }>
                <input class="input" use:focus_on_mount placeholder="Folder name" prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev))/>
                <button class="btn primary" type="submit">"Create folder"</button>
            </form>
        </Dialog>
    }
}

#[component]
fn MoveDialog(vault: String, id: String) -> impl IntoView {
    let ui = ui();
    let (folders, current) = step(|c| {
        (
            c.replicas
                .get(&vault)
                .map(|r| r.index.folders())
                .unwrap_or_default(),
            c.entry(&vault, &id)
                .map(|e| notekpr_core::paths::parent(&e.path).to_string())
                .unwrap_or_default(),
        )
    });
    let mut all = vec![String::new()];
    all.extend(folders);
    view! {
        <Dialog title="Move to folder">
            <div class="list">
                {all.into_iter().map(|f| {
                    let (v, i, f2) = (vault.clone(), id.clone(), f.clone());
                    let is_current = f == current;
                    view! {
                        <button class="list-row" disabled=is_current on:click=move |_| {
                            match actions::move_entry(&v, &i, &f2) { Ok(files) => { ui.modal.set(None); state::success(actions::moved_message(files)); } Err(e) => state::error(e) }
                        }>
                            <Icon name="folder"/><span class="grow">{if f.is_empty() { "(vault root)".to_string() } else { f.clone() }}</span>
                            {is_current.then(|| view! { <span class="muted small">"current"</span> })}
                        </button>
                    }
                }).collect_view()}
            </div>
        </Dialog>
    }
}

/// Delete one's account: what goes and what stays, an export first if
/// wanted, and "delete" typed to be sure. Shared vaults one is the last
/// owner of are made someone else's too, or deleted, first.
#[component]
fn DeleteAccountDialog() -> impl IntoView {
    let ui = ui();
    let typed = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let err = RwSignal::new(None::<String>);
    // Our agents go with us: a vault only they share with us is ours alone.
    let agents = RwSignal::new(Vec::<String>::new());
    leptos::task::spawn_local(async move {
        if let Ok(a) = api::get::<Vec<AgentInfo>>("/agents").await {
            agents.set(a.into_iter().map(|a| a.id).collect());
        }
    });
    let vaults = ui.vaults.get_untracked();
    // Our vaults: whether someone else (no agent of ours) is in each, as its
    // log says (else the server's member count).
    let owned: Vec<(state::VaultView, Option<Vec<String>>)> = step(|c| {
        vaults
            .iter()
            .filter(|v| v.role == Role::Owner)
            .map(|v| {
                let others = c
                    .member_logs
                    .get(&v.id)
                    .and_then(|l| l.state.as_ref())
                    .map(|s| {
                        s.members
                            .keys()
                            .filter(|u| **u != c.user_id)
                            .cloned()
                            .collect()
                    });
                (v.clone(), others)
            })
            .collect()
    });
    let names = |vs: Vec<&state::VaultView>| {
        vs.iter()
            .map(|v| format!("“{}”", v.name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let vaults_word = |n: usize| if n == 1 { "vault" } else { "vaults" };
    // (Ours alone, the last owner of shared ones, owned with others.)
    let split = Memo::new(move |_| {
        let agents = agents.get();
        let mut out = (Vec::new(), Vec::new(), Vec::new());
        for (v, others) in &owned {
            let shared = match others {
                Some(o) => o.iter().any(|u| !agents.contains(u)),
                None => v.shared,
            };
            if v.owners > 1 {
                out.2.push(v.clone());
            } else if shared {
                out.1.push(v.clone());
            } else {
                out.0.push(v.clone());
            }
        }
        out
    });
    let joined = names(vaults.iter().filter(|v| v.role != Role::Owner).collect());
    let everything: Vec<String> = vaults
        .iter()
        .filter(|v| v.loaded)
        .map(|v| v.id.clone())
        .collect();
    let export = move |_| {
        let all = everything.clone();
        busy.set(true);
        leptos::task::spawn_local(async move {
            actions::export_account(all, true).await;
            busy.set(false);
        });
    };
    let delete = move |_| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            match state::delete_account().await {
                Ok(()) => ui.modal.set(None),
                Err(e) => {
                    err.set(Some(e));
                    busy.set(false);
                }
            }
        });
    };
    let blocked = move || !split.with(|s| s.1.is_empty());
    view! {
        <Dialog title="Delete your account">
            {move || err.get().map(|e| view! { <div class="alert error">{e}</div> })}
            <div class="stack">
                {move || split.with(|s| (!s.1.is_empty()).then(|| view! {
                    <div class="alert last-owner">
                        <p>{format!("You're the only owner of {} other people use. First, for each: make someone else an owner (they keep it, and you leave it with your account), or delete it.", if s.1.len() == 1 { "a vault" } else { "vaults" })}</p>
                        <div class="stack">
                            {s.1.iter().map(|v| {
                                let (a, b) = (v.id.clone(), v.id.clone());
                                view! {
                                    <div class="row last-owner-vault">
                                        <span class="grow">{format!("“{}”", v.name)}</span>
                                        <button class="btn small" on:click=move |_| ui.modal.set(Some(Modal::Share(a.clone())))><Icon name="users"/>" Make someone owner"</button>
                                        <button class="btn small ghost" on:click=move |_| ui.modal.set(Some(Modal::VaultSettings(b.clone())))>"Delete it…"</button>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    </div>
                }))}
                <p>"Your account on this server is deleted for good, with everything that is yours here:"</p>
                <ul class="small delete-what">
                    {move || split.with(|s| (!s.0.is_empty()).then(|| view! { <li>{format!("your {} {};", vaults_word(s.0.len()), names(s.0.iter().collect()))}</li> }))}
                    {move || split.with(|s| (!s.2.is_empty()).then(|| view! { <li>{format!("you leave the {} you own with others, {}; they keep {};", vaults_word(s.2.len()), names(s.2.iter().collect()), if s.2.len() == 1 { "it" } else { "them" })}</li> }))}
                    {(!joined.is_empty()).then(|| view! { <li>{format!("you leave what is shared with you ({joined}); its owners keep it;")}</li> })}
                    <li>"your quick notes, AI agents, devices and sessions."</li>
                </ul>
                <p class="muted small">"Moving to another server? Export first and import the .zip there. Signing in here again starts a new, empty account."</p>
                <div class="row">
                    <button class="btn" disabled=move || busy.get() on:click=export><Icon name="download"/>" Export everything first"</button>
                </div>
                <label class="stack small">
                    "Type delete to confirm"
                    <input class="input delete-confirm" autocomplete="off" prop:value=move || typed.get()
                        on:input=move |ev| typed.set(event_target_value(&ev))/>
                </label>
                <div class="row">
                    <button class="btn danger delete-account-now"
                        disabled=move || busy.get() || blocked() || !typed.get().trim().eq_ignore_ascii_case("delete")
                        on:click=delete>"Delete my account"</button>
                    <button class="btn ghost" on:click=move |_| ui.modal.set(None)>"Cancel"</button>
                </div>
            </div>
        </Dialog>
    }
}

#[component]
fn ImportDialog(vault: String) -> impl IntoView {
    let ui = ui();
    let busy = RwSignal::new(false);
    let run = move |dir: bool, v: String| {
        actions::pick_files(
            dir,
            if dir { "" } else { ".md,.markdown,.txt,.zip" },
            move |files| {
                busy.set(true);
                leptos::task::spawn_local(async move {
                    let items = actions::files_to_import(files).await;
                    actions::import(&v, items).await;
                    busy.set(false);
                    ui.modal.set(None);
                });
            },
        );
    };
    let run2 = run;
    // From Notion: the exports read, what they hold, and what not to import.
    let picked = StoredValue::new(None::<std::sync::Arc<notion::Picked>>);
    let items = RwSignal::new(Vec::<notekpr_notion::Item>::new());
    let into = RwSignal::new(String::new());
    let skipped = RwSignal::new(std::collections::BTreeSet::<String>::new());
    let pick_notion = move |v: String| {
        actions::pick_files(false, ".zip", move |files| {
            if files.is_empty() {
                return;
            }
            busy.set(true);
            leptos::task::spawn_local(async move {
                match notion::read(&v, files).await {
                    Ok(p) => {
                        // What came in full already starts unticked.
                        skipped.set(
                            p.items
                                .iter()
                                .filter(|i| i.notes > 0 && i.already >= i.notes)
                                .map(|i| i.id.clone())
                                .collect(),
                        );
                        into.set(p.opts.into.clone());
                        items.set(p.items.clone());
                        picked.set_value(Some(std::sync::Arc::new(p)));
                    }
                    Err(e) => state::error(e),
                }
                busy.set(false);
            });
        });
    };
    let import_notion = move |v: String| {
        let Some(p) = picked.get_value() else {
            return;
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            notion::import(&v, &p, skipped.get_untracked()).await;
            busy.set(false);
            ui.modal.set(None);
        });
    };
    let back = move |_| {
        picked.set_value(None);
        items.set(Vec::new());
    };
    let (v1, v2, v3, v4) = (vault.clone(), vault.clone(), vault.clone(), vault.clone());
    let _ = EntryKind::Note;
    let item_row = move |i: notekpr_notion::Item| {
        let (id, id2) = (i.id.clone(), i.id.clone());
        let mut about = vec![match i.rows {
            Some(n) => util::count(n, "row", "rows"),
            None => util::count(i.notes, "note", "notes"),
        }];
        if i.already >= i.notes && i.notes > 0 {
            about.push("already here".into());
        } else if i.already > 0 {
            about.push(format!("{} already here", i.already));
        }
        if i.linked {
            about.push("shown in a linked view".into());
        }
        view! {
            <label class="check notion-item">
                <input type="checkbox" prop:checked=move || !skipped.with(|s| s.contains(&id))
                    on:change=move |ev| {
                        let on = event_target_checked(&ev);
                        skipped.update(|s| { if on { s.remove(&id2); } else { s.insert(id2.clone()); } });
                    }/>
                <span class="notion-icon">{i.icon.clone().unwrap_or_else(|| "📄".into())}</span>
                <span class="grow ellipsis">{i.title.clone()}</span>
                <span class="muted small">{about.join(" · ")}</span>
            </label>
        }
    };
    let nothing = move || items.with(|all| all.iter().all(|i| skipped.with(|s| s.contains(&i.id))));
    view! {
        <Dialog title="Import notes">
            <Show when=move || items.with(Vec::is_empty) fallback=move || view! {
                <p>"From Notion, into "<b>{move || format!("{}/", into.get())}</b>". Choose what to import:"</p>
                <div class="export-choice notion-items">
                    {move || items.get().into_iter().map(item_row).collect_view()}
                </div>
                <p class="muted small">"Pages become notes, databases folders of notes with a table of their rows, or checklists. Links between pages stay links. A note, “Imported from Notion”, lists what didn't come along."</p>
                <div class="row">
                    <button class="btn primary notion-import" disabled=move || busy.get() || nothing()
                        on:click={ let v = v4.clone(); move |_| import_notion(v.clone()) }>"Import"</button>
                    <button class="btn ghost" disabled=move || busy.get() on:click=back>"Back"</button>
                </div>
                <Show when=move || busy.get()><p class="muted"><span class="spinner inline"></span>" Importing…"</p></Show>
            }>
                <p>"Bring in Markdown notes from Obsidian, other apps or a previous export. Folder structure and attachments are kept. Files are encrypted on this device before upload."</p>
                <div class="stack">
                    <button class="btn" disabled=move || busy.get() on:click={ let v = v1.clone(); move |_| run(true, v.clone()) }><Icon name="folder"/>" Import a folder…"</button>
                    <button class="btn" disabled=move || busy.get() on:click={ let v = v2.clone(); move |_| run2(false, v.clone()) }><Icon name="file"/>" Import files or a .zip…"</button>
                    <button class="btn notion-pick" disabled=move || busy.get() on:click={ let v = v3.clone(); move |_| pick_notion(v.clone()) }><Icon name="upload"/>" Import from Notion…"</button>
                </div>
                <p class="muted small">"From Notion: export a page or database as HTML (⋯ → Export, with subpages and folders for them), then import its .zip here. Import more of them one after the other: what came already isn't imported again, and links find it."</p>
                <Show when=move || busy.get()><p class="muted"><span class="spinner inline"></span>" Importing…"</p></Show>
            </Show>
        </Dialog>
    }
}
