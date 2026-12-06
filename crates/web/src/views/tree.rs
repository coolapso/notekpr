//! The file tree of a vault (folders, notes, attachments).

use super::focus_on_mount;
use std::collections::{BTreeMap, BTreeSet};

use leptos::portal::Portal;
use leptos::prelude::*;
use notekpr_core::doc::EntryKind;
use notekpr_core::moving::What;
use notekpr_core::{order, paths};
use wasm_bindgen::JsCast;

use crate::actions::{self, Spot};
use crate::state::{self, Modal, Route, ui};
use crate::util;
use crate::views::icons::Icon;

#[derive(Clone, Debug, PartialEq)]
struct Row {
    key: String,
    id: Option<String>,
    kind: EntryKind,
    path: String,
    name: String,
    depth: usize,
    expanded: bool,
    has_children: bool,
    /// A note shared individually with people outside the vault.
    shared: bool,
    /// A note anyone with its link can read (docs/protocol.md §5.7).
    public: bool,
    icon: Option<state::EntryIcon>,
    /// Another app's drawing file, shown as a drawing.
    other_apps: bool,
}

fn build_rows(vault: &str, expanded: &BTreeSet<String>) -> Vec<Row> {
    type Ids = BTreeSet<String>;
    let (entries, shared, public, other_apps): (_, Ids, Ids, Ids) = state::step(|c| {
        let shared = c
            .replicas
            .get(vault)
            .map(|r| r.shared.clone())
            .unwrap_or_default();
        let public = c
            .public
            .get(vault)
            .map(|l| l.iter().map(|l| l.object_id.clone()).collect())
            .unwrap_or_default();
        let entries = c.live_entries(vault);
        let other_apps = entries
            .iter()
            .filter(|e| crate::drawings::is_other_apps_entry(c, vault, e))
            .map(|e| e.id.clone())
            .collect();
        (entries, shared, public, other_apps)
    });
    let children = order::tree(&entries);
    let mut out = Vec::new();
    let walk = Walk {
        children: &children,
        expanded,
        shared: &shared,
        public: &public,
        other_apps: &other_apps,
    };
    walk.rows("", 0, &mut out);
    out
}

/// The rows of the open part of the tree, each folder's children in order.
struct Walk<'a> {
    children: &'a BTreeMap<String, Vec<order::Child>>,
    expanded: &'a BTreeSet<String>,
    shared: &'a BTreeSet<String>,
    public: &'a BTreeSet<String>,
    other_apps: &'a BTreeSet<String>,
}

impl Walk<'_> {
    fn rows(&self, parent: &str, depth: usize, out: &mut Vec<Row>) {
        for c in self.children.get(parent).into_iter().flatten() {
            let folder = c.is_folder();
            let e = c.entry.as_ref();
            let expanded = folder && self.expanded.contains(&c.path);
            out.push(Row {
                key: match e {
                    Some(e) if !folder => format!("f:{}", e.id),
                    _ => format!("d:{}", c.path),
                },
                id: e.map(|e| e.id.clone()),
                kind: e.map_or(EntryKind::Folder, |e| e.kind),
                path: c.path.clone(),
                name: c.name().to_string(),
                depth,
                expanded,
                has_children: folder && self.children.get(&c.path).is_some_and(|l| !l.is_empty()),
                shared: !folder && e.is_some_and(|e| self.shared.contains(&e.id)),
                public: !folder && e.is_some_and(|e| self.public.contains(&e.id)),
                icon: e.and_then(state::EntryIcon::of),
                other_apps: e.is_some_and(|e| self.other_apps.contains(&e.id)),
            });
            if expanded {
                self.rows(&c.path, depth + 1, out);
            }
        }
    }
}

/// What is being dragged in the tree.
#[derive(Clone, Debug, PartialEq)]
struct Dragged {
    path: String,
    folder: bool,
}

/// Where `d` lands when dropped `f` of the way down the row of `path`
/// (`open`: an expanded folder showing its contents below it). Folders stay
/// above notes, so each only goes between its own kind; otherwise into the
/// folder. `None`: not on itself or into itself.
fn spot_for(d: &Dragged, path: &str, folder: bool, open: bool, f: f64) -> Option<Spot> {
    if d.path == path || (d.folder && paths::is_within(path, &d.path)) {
        return None;
    }
    Some(match (d.folder, folder) {
        (true, false) => Spot::Into(paths::parent(path).to_string()),
        (false, true) => Spot::Into(path.to_string()),
        (true, true) if f < 0.25 => Spot::Before(path.to_string()),
        (true, true) if f > 0.75 && !open => Spot::After(path.to_string()),
        (true, true) => Spot::Into(path.to_string()),
        (false, false) if f < 0.5 => Spot::Before(path.to_string()),
        (false, false) => Spot::After(path.to_string()),
    })
}

/// The element of the event's target matching `css` (Leptos delegates
/// events, so `current_target` isn't the element with the handler).
fn target_within(ev: &web_sys::Event, css: &str) -> Option<web_sys::Element> {
    ev.target()?
        .dyn_into::<web_sys::Element>()
        .ok()?
        .closest(css)
        .ok()
        .flatten()
}

/// How far down the row under the pointer it is, from 0 to 1.
fn fraction_down(ev: &web_sys::DragEvent) -> f64 {
    let Some(row) = target_within(ev, ".tree-row") else {
        return 0.5;
    };
    let r = row.get_bounding_client_rect();
    if r.height() <= 0.0 {
        return 0.5;
    }
    ((f64::from(ev.client_y()) - r.top()) / r.height()).clamp(0.0, 1.0)
}

/// `aria-level`, which Leptos has no typed attribute for.
fn aria_level(el: web_sys::Element, level: usize) {
    let _ = el.set_attribute("aria-level", &level.to_string());
}

/// Where the tree's menu opens, in the window's coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    /// At the pointer, after a right-click.
    Pointer(f64, f64),
    /// Below a button (its edges), after a click on it or from the keyboard.
    Below {
        left: f64,
        top: f64,
        right: f64,
        bottom: f64,
    },
}

impl At {
    fn below(r: &web_sys::DomRect) -> At {
        At::Below {
            left: r.left(),
            top: r.top(),
            right: r.right(),
            bottom: r.bottom(),
        }
    }
}

/// How far the menu keeps from the window's edges.
const EDGE: f64 = 4.0;

/// Where a `w`×`h` menu goes in a `win_w`×`win_h` window, as `(left, top)`:
/// down and to the right of the pointer, or below the button with its right
/// edge at the button's. Where it would leave the window it opens upward
/// (above the button) or the other way, if it fits there; otherwise it moves
/// in as far as it must, and a menu bigger than the window starts at its top
/// or left edge.
fn place(at: At, w: f64, h: f64, win_w: f64, win_h: f64) -> (f64, f64) {
    // `ahead` unless it runs past `end` and `back` doesn't run past the start.
    let pick = |ahead: f64, back: f64, size: f64, end: f64| {
        if ahead + size > end - EDGE && back >= EDGE {
            back
        } else {
            ahead
        }
    };
    let (left, top) = match at {
        At::Pointer(x, y) => (pick(x, x - w, w, win_w), pick(y, y - h, h, win_h)),
        At::Below {
            left,
            top,
            right,
            bottom,
        } => (
            if right - w < EDGE { left } else { right - w },
            pick(bottom + 2.0, top - 2.0 - h, h, win_h),
        ),
    };
    (
        left.min(win_w - EDGE - w).max(EDGE),
        top.min(win_h - EDGE - h).max(EDGE),
    )
}

/// The tree's open menu.
#[derive(Clone, Debug, PartialEq)]
struct OpenMenu {
    /// Whose: an entry's, or `None` for the vault's top level.
    row: Option<Row>,
    at: At,
    /// Opened from the keyboard: its first item takes the focus, and the
    /// entry's button it was opened from gets it back.
    back: Option<Back>,
}

/// An entry's button, by what it is: rows are drawn anew by their place,
/// so an element kept from before may be another entry's by then.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Back {
    /// Its name.
    Item,
    /// Its "…".
    More,
}

impl Back {
    /// The entry's button that `el` is (or is in).
    fn of(el: Option<&web_sys::Element>) -> Back {
        match el.and_then(|e| e.closest(".tree-more").ok().flatten()) {
            Some(_) => Back::More,
            None => Back::Item,
        }
    }
}

/// Whether an entry's menu has anything in it: those who can't change the
/// vault only star notes and download files.
fn has_menu(kind: EntryKind, writable: bool) -> bool {
    writable || matches!(kind, EntryKind::Note | EntryKind::Attachment)
}

/// Whether `ev` asks for a menu from the keyboard: the Menu key or
/// Shift+F10.
fn is_menu_key(ev: &web_sys::KeyboardEvent) -> bool {
    let key = ev.key();
    key == "ContextMenu" || (key == "F10" && ev.shift_key() && !ev.ctrl_key() && !ev.alt_key())
}

#[component]
pub fn Tree(vault: String) -> impl IntoView {
    let ui = ui();
    let expanded = RwSignal::new(BTreeSet::<String>::new());
    let menu = RwSignal::new(None::<OpenMenu>);
    let open_menu = move |row: Option<Row>, at: At, back: Option<Back>| {
        menu.set(Some(OpenMenu { row, at, back }));
    };
    let tree_el = NodeRef::<leptos::html::Div>::new();
    Effect::new(move |_| {
        ui.close_menus.track();
        menu.set(None);
    });
    let renaming = RwSignal::new(None::<String>);
    let rename_text = RwSignal::new(String::new());
    let dragging = RwSignal::new(None::<Dragged>);
    let drop_target = RwSignal::new(None::<Spot>);
    // Set on every `dragover` (many a second): only notify on a change.
    let aim = move |s: Option<Spot>| {
        if drop_target.with_untracked(|t| *t != s) {
            drop_target.set(s);
        }
    };
    let v0 = vault.clone();

    // Folders open and close only when clicked, so nothing moves by itself.
    // A closed folder holding the open note is marked instead.
    let v_open = vault.clone();
    let open_path = Memo::new(move |_| {
        ui.tree_rev.track();
        match ui.route.get() {
            Route::Note(v, n) if v == v_open => state::step(|c| c.entry(&v, &n)).map(|e| e.path),
            _ => None,
        }
    });

    let v_rows = vault.clone();
    let rows = Memo::new(move |_| {
        ui.tree_rev.get();
        ui.public_rev.track();
        // A note's front matter can make it Obsidian's drawing.
        ui.content_rev.track();
        build_rows(&v_rows, &expanded.get())
    });
    // An entry gone or changed (renamed elsewhere, say) while its menu is
    // open takes the menu along: it shows what was.
    Effect::new(move |_| {
        let stale = rows.with(|rows| {
            menu.with_untracked(|m| {
                m.as_ref()
                    .and_then(|m| m.row.as_ref())
                    .is_some_and(|r| !rows.contains(r))
            })
        });
        if stale {
            menu.set(None);
        }
    });
    // And so does being allowed to change the vault, or no longer.
    let writable_now = Memo::new({
        let v = vault.clone();
        move |_| {
            ui.vaults.track();
            state::step(|c| c.can_write(&v))
        }
    });
    Effect::new(move |was: Option<bool>| {
        let now = writable_now.get();
        if was.is_some_and(|was| was != now) {
            menu.set(None);
        }
        now
    });
    let can_write = {
        let v = vault.clone();
        move || {
            ui.vaults.get();
            state::step(|c| c.can_write(&v))
        }
    };
    let can_write2 = can_write.clone();
    let vroot = vault.clone();
    let vmenu = vault.clone();
    let vtop = vault.clone();

    view! {
        <div class="tree" role="tree" node_ref=tree_el
            class:drop=move || drop_target.with(|t| matches!(t, Some(Spot::Into(f)) if f.is_empty()))
            // Empty space (rows handle their own): the vault's top level.
            on:contextmenu=move |ev: web_sys::MouseEvent| {
                if target_within(&ev, "input, textarea").is_some() || !state::step(|c| c.can_write(&vtop)) {
                    return;
                }
                ev.prevent_default();
                open_menu(None, At::Pointer(f64::from(ev.client_x()), f64::from(ev.client_y())), None);
            }
            // Rows say where a drop over them lands; elsewhere it's the top level.
            on:dragover=move |ev: web_sys::DragEvent| {
                if dragging.with_untracked(Option::is_some) {
                    ev.prevent_default();
                    aim(Some(Spot::Into(String::new())));
                }
            }
            on:dragleave=move |ev: web_sys::DragEvent| {
                // Only when leaving the tree, not when moving between rows.
                let tree = target_within(&ev, ".tree");
                let to = ev.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok());
                if !tree.is_some_and(|t| t.contains(to.as_ref())) {
                    aim(None);
                }
            }
            on:drop={
                let v = vroot.clone();
                move |ev: web_sys::DragEvent| {
                    ev.prevent_default();
                    let (d, spot) = (dragging.get_untracked(), drop_target.get_untracked());
                    dragging.set(None);
                    drop_target.set(None);
                    let (Some(d), Some(spot)) = (d, spot) else { return };
                    if let Spot::Into(f) = &spot && !f.is_empty() {
                        expanded.update(|s| { s.insert(f.clone()); });
                    }
                    if let Err(e) = actions::place_entry(&v, &d.path, &spot) { state::error(e); }
                }
            }>
            // Not `<For>`: tachys 0.2's keyed diff can put a row in the wrong
            // place when rows move and others appear or go in one update.
            {move || {
                // Only those who can change the vault move things.
                let writable = can_write2();
                let draggable = if writable { "true" } else { "false" };
                rows.get().into_iter().map(|row| {
                    let vault = v0.clone();
                    let row2 = row.clone();
                    let is_folder = row.kind == EntryKind::Folder;
                    let with_menu = has_menu(row.kind, writable);
                    let id = row.id.clone();
                    let path = row.path.clone();
                    let key = row.key.clone();
                    let key2 = key.clone();
                    let key3 = key.clone();
                    let menu_open = move || menu.with(|m| m.as_ref().and_then(|m| m.row.as_ref()).is_some_and(|r| r.key == key2));
                    // Right-click, or the Menu key or Shift+F10 on the row.
                    let on_contextmenu = {
                        let row = row.clone();
                        move |ev: web_sys::MouseEvent| {
                            if !with_menu || target_within(&ev, "input, textarea").is_some() {
                                return;
                            }
                            ev.prevent_default();
                            ev.stop_propagation();
                            let Some(el) = target_within(&ev, ".tree-row") else { return };
                            let (x, y) = (f64::from(ev.client_x()), f64::from(ev.client_y()));
                            let r = el.get_bounding_client_rect();
                            if (r.left()..=r.right()).contains(&x) && (r.top()..=r.bottom()).contains(&y) {
                                open_menu(Some(row.clone()), At::Pointer(x, y), None);
                            } else if let Ok(Some(more)) = el.query_selector(".tree-more") {
                                // From the keyboard (the browser's own Menu key): where
                                // the "…" button's menu opens.
                                let focused = util::document().active_element();
                                open_menu(Some(row.clone()), At::below(&more.get_bounding_client_rect()), Some(Back::of(focused.as_ref())));
                            }
                        }
                    };
                    let on_keydown = {
                        let row = row.clone();
                        move |ev: web_sys::KeyboardEvent| {
                            if !with_menu || !is_menu_key(&ev) || target_within(&ev, "input, textarea").is_some() {
                                return;
                            }
                            let Some(more) = target_within(&ev, ".tree-row").and_then(|el| el.query_selector(".tree-more").ok().flatten()) else { return };
                            ev.prevent_default();
                            ev.stop_propagation();
                            let back = Back::of(target_within(&ev, ".tree-more").as_ref());
                            open_menu(Some(row.clone()), At::below(&more.get_bounding_client_rect()), Some(back));
                        }
                    };
                    let active = {
                        let id = id.clone();
                        move || matches!(ui.route.get(), Route::Note(_, n) if Some(&n) == id.as_ref())
                    };
                    let holds_open = {
                        let path = path.clone();
                        let closed = is_folder && !row.expanded;
                        move || closed && open_path.get().is_some_and(|p| paths::is_within(&p, &path))
                    };
                    let icon = match row.kind {
                        EntryKind::Folder => "folder",
                        // Other apps' drawing files show as drawings.
                        _ if row.other_apps => "drawing",
                        EntryKind::Note => "file",
                        EntryKind::Drawing => "drawing",
                        EntryKind::Attachment => match paths::media(&row.name) {
                            Some(paths::Media::Video) => "video",
                            Some(paths::Media::Audio) => "audio",
                            None if crate::util::is_image(&row.name) => "image",
                            None => "paperclip",
                        },
                    };
                    let indent = 8 + row.depth * 14;
                    let indent = format!("padding-left:{indent}px;--indent:{indent}px");
                    let on_click = {
                        let vault = vault.clone();
                        let id = id.clone();
                        let path = path.clone();
                        let kind = row.kind;
                        move |_| {
                            match kind {
                                EntryKind::Folder => expanded.update(|s| { if !s.remove(&path) { s.insert(path.clone()); } }),
                                // A file opens its page: what it shows, the notes using it.
                                EntryKind::Note | EntryKind::Drawing | EntryKind::Attachment => if let Some(id) = &id { state::navigate(Route::Note(vault.clone(), id.clone())); },
                            }
                        }
                    };
                    let open = row.expanded && row.has_children;
                    let (p1, p2, p3, p4, p5) = (path.clone(), path.clone(), path.clone(), path.clone(), path.clone());
                    view! {
                        <div class="tree-row" role="treeitem" use:aria_level={row.depth + 1} data-key=row.key.clone()
                            aria-expanded=is_folder.then(|| row.expanded.to_string())
                            class:active=active class:holds-open=holds_open class:folder=is_folder
                            class:menu-open=menu_open
                            on:contextmenu=on_contextmenu on:keydown=on_keydown
                            class:drop=move || drop_target.with(|t| matches!(t, Some(Spot::Into(f)) if *f == p1))
                            class:drop-before=move || drop_target.with(|t| matches!(t, Some(Spot::Before(p)) if *p == p2))
                            class:drop-after=move || drop_target.with(|t| matches!(t, Some(Spot::After(p)) if *p == p3))
                            style=indent draggable=draggable
                            on:dragstart=move |ev: web_sys::DragEvent| {
                                if let Some(dt) = ev.data_transfer() {
                                    dt.set_effect_allowed("move");
                                    let _ = dt.set_data("text/x-notekpr-entry", &p4);
                                }
                                dragging.set(Some(Dragged { path: p4.clone(), folder: is_folder }));
                            }
                            on:dragend=move |_| {
                                dragging.set(None);
                                aim(None);
                            }
                            on:dragover=move |ev: web_sys::DragEvent| {
                                let Some(spot) = dragging.with_untracked(|d| {
                                    d.as_ref().map(|d| spot_for(d, &p5, is_folder, open, fraction_down(&ev)))
                                }) else { return };
                                // Here, not the tree's top level (nowhere when on itself).
                                ev.stop_propagation();
                                if spot.is_some() {
                                    ev.prevent_default();
                                }
                                aim(spot);
                            }>
                            {move || if renaming.get().as_deref() == Some(key3.as_str()) {
                                let row = row2.clone();
                                let vault = vault.clone();
                                view! {
                                    <form class="tree-rename" on:submit=move |ev| {
                                        ev.prevent_default();
                                        let name = rename_text.get_untracked();
                                        let res = match &row.id {
                                            Some(id) => actions::rename_entry(&vault, id, &name),
                                            None => actions::rename_implicit_folder(&vault, &row.path, &name),
                                        };
                                        match res { Ok(()) => renaming.set(None), Err(e) => state::error(e) }
                                    }>
                                        <input class="input small" use:focus_on_mount prop:value=move || rename_text.get()
                                            on:input=move |ev| rename_text.set(event_target_value(&ev))
                                            on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Escape" { renaming.set(None); }
                                            on:blur=move |_| renaming.set(None)/>
                                    </form>
                                }.into_any()
                            } else {
                                let name = row2.name.clone();
                                let caret = if is_folder { if row2.expanded { "chevron-down" } else { "chevron-right" } } else { "" };
                                view! {
                                    <button class="tree-item" on:click=on_click.clone() title=row2.path.clone()>
                                        {(!caret.is_empty()).then(|| view! { <Icon name=caret class="caret"/> })}
                                        {super::entry_icon(row2.icon.clone(), icon)}
                                        <span class="name">{name}</span>
                                        {row2.shared.then(|| view! { <span class="shared-mark" title="Shared individually with people outside the vault"><Icon name="users"/></span> })}
                                        {row2.public.then(|| view! { <span class="shared-mark public-mark" title="Public: anyone with its link can read it"><Icon name="globe"/></span> })}
                                    </button>
                                }.into_any()
                        }}
                        // For touch screens and keyboards (and anyone else).
                        {with_menu.then(|| {
                            let row = row.clone();
                            let key = key.clone();
                            view! {
                                <button class="tree-more" title="More" aria-label="More" aria-haspopup="menu" on:click=move |ev: web_sys::MouseEvent| {
                                    ev.stop_propagation();
                                    if menu.with_untracked(|m| m.as_ref().and_then(|m| m.row.as_ref()).is_some_and(|r| r.key == key)) {
                                        menu.set(None);
                                        return;
                                    }
                                    let Some(more) = target_within(&ev, ".tree-more") else { return };
                                    // No clicks counted: Enter or Space.
                                    let back = (ev.detail() == 0).then_some(Back::More);
                                    open_menu(Some(row.clone()), At::below(&more.get_bounding_client_rect()), back);
                                }><Icon name="more"/></button>
                            }
                        })}
                    </div>
                }
                }).collect_view()
            }}
            {
                let v = vault.clone();
                move || (rows.get().is_empty() && ui.vaults.get().iter().any(|x| x.id == v && x.loaded)).then(|| view! {
                    <div class="tree-empty muted small">"No notes yet."</div>
                })
            }
            {
                let can_write = can_write.clone();
                let v = vault.clone();
                move || can_write().then(|| {
                    let v = v.clone();
                    view! { <button class="tree-add" on:click=move |_| actions::new_note(&v, "")><Icon name="plus"/>" New note"</button> }
                })
            }
        </div>
        // In the page's body, so the sidebar's scrolling can't cut it off.
        <Portal>
            {
                let vault = vmenu.clone();
                move || menu.get().map(|open| view! {
                    <TreeMenu vault=vault.clone() open=open menu=menu tree=tree_el
                        renaming=renaming rename_text=rename_text expanded=expanded/>
                })
            }
        </Portal>
    }
}

/// The tree's menu, fixed to the window: placed once it is drawn (its size
/// known), its first item focused when opened from the keyboard. It closes
/// when the sidebar scrolls, since its entry moves away, and when the
/// window changes size.
#[component]
fn TreeMenu(
    vault: String,
    open: OpenMenu,
    menu: RwSignal<Option<OpenMenu>>,
    tree: NodeRef<leptos::html::Div>,
    renaming: RwSignal<Option<String>>,
    rename_text: RwSignal<String>,
    expanded: RwSignal<BTreeSet<String>>,
) -> impl IntoView {
    let el = NodeRef::<leptos::html::Div>::new();
    let listeners = StoredValue::new_local(Vec::<util::Listener>::new());
    let OpenMenu { row, at, back } = open;
    let key = row.as_ref().map(|r| r.key.clone());
    Effect::new(move |placed: Option<bool>| {
        let Some(m) = el.get() else { return false };
        if placed == Some(true) {
            return true;
        }
        let r = m.get_bounding_client_rect();
        let (win_w, win_h) = util::document()
            .document_element()
            .map_or((r.right(), r.bottom()), |d| {
                (f64::from(d.client_width()), f64::from(d.client_height()))
            });
        let (left, top) = place(at, r.width(), r.height(), win_w, win_h);
        let style = web_sys::HtmlElement::style(&m);
        let _ = style.set_property("left", &format!("{left:.0}px"));
        let _ = style.set_property("top", &format!("{top:.0}px"));
        let _ = style.remove_property("visibility");
        if back.is_some() {
            focus_item(&m, |_, _| 0);
        }
        let close = move |_| menu.set(None);
        let mut on = vec![util::Listener::new(&util::window(), "resize", close)];
        if let Some(scroller) = tree
            .get_untracked()
            .and_then(|t| t.closest(".sb-scroll").ok().flatten())
        {
            on.push(util::Listener::new(&scroller, "scroll", close));
        }
        listeners.set_value(on);
        true
    });
    // Opened from the keyboard and closed: the focus goes back to the
    // entry's button, unless something else has taken it.
    on_cleanup(move || {
        let (Some(back), Some(key)) = (back, key) else {
            return;
        };
        let active = util::document().active_element();
        let lost = active.as_ref().is_none_or(|a| {
            a.tag_name() == "BODY" || a.closest(".tree-menu").ok().flatten().is_some()
        });
        let button = match back {
            Back::Item => ".tree-item",
            Back::More => ".tree-more",
        };
        let found = tree
            .try_get_untracked()
            .flatten()
            .and_then(|t| t.query_selector_all(".tree-row").ok())
            .and_then(|rows| {
                (0..rows.length())
                    .filter_map(|i| rows.item(i)?.dyn_into::<web_sys::Element>().ok())
                    .find(|r| r.get_attribute("data-key").as_deref() == Some(key.as_str()))
            })
            .and_then(|r| r.query_selector(button).ok().flatten())
            .and_then(|b| b.dyn_into::<web_sys::HtmlElement>().ok());
        if lost && let Some(b) = found {
            let _ = b.focus();
        }
    });
    let writable = state::step(|c| c.can_write(&vault));
    let items = match row {
        Some(row) => view! {
            <RowMenu vault=vault row=row writable=writable menu=menu renaming=renaming rename_text=rename_text expanded=expanded/>
        }
        .into_any(),
        None => view! { <TopMenu vault=vault menu=menu/> }.into_any(),
    };
    view! {
        // Drawn at the window's corner first, so nothing squeezes it
        // before it is measured.
        <div class="menu tree-menu" node_ref=el style="left:0;top:0;visibility:hidden"
            on:contextmenu=|ev: web_sys::MouseEvent| ev.prevent_default()
            on:keydown=move |ev: web_sys::KeyboardEvent| {
                let Some(m) = el.get_untracked() else { return };
                match ev.key().as_str() {
                    "ArrowDown" => focus_item(&m, |at, n| at.map_or(0, |i| (i + 1) % n)),
                    "ArrowUp" => focus_item(&m, |at, n| at.map_or(n - 1, |i| (i + n - 1) % n)),
                    "Home" => focus_item(&m, |_, _| 0),
                    "End" => focus_item(&m, |_, n| n - 1),
                    _ => return,
                }
                ev.prevent_default();
            }>
            {items}
        </div>
    }
}

/// Focus the item of `menu` that `pick` picks, given the focused one's
/// place (if any) among its `n` items.
fn focus_item(menu: &web_sys::Element, pick: impl Fn(Option<usize>, usize) -> usize) {
    let Ok(list) = menu.query_selector_all("button") else {
        return;
    };
    let items: Vec<web_sys::HtmlElement> = (0..list.length())
        .filter_map(|i| list.item(i)?.dyn_into().ok())
        .collect();
    if items.is_empty() {
        return;
    }
    let active = util::document().active_element();
    let at = items.iter().position(|b| {
        active
            .as_ref()
            .is_some_and(|a| a == b.unchecked_ref::<web_sys::Element>())
    });
    if let Some(b) = items.get(pick(at, items.len())) {
        let _ = b.focus();
    }
}

/// The vault's top level, from a right-click on empty space in the tree.
#[component]
fn TopMenu(vault: String, menu: RwSignal<Option<OpenMenu>>) -> impl IntoView {
    let ui = ui();
    let close = move || menu.set(None);
    let (v1, v2, v3) = (vault.clone(), vault.clone(), vault);
    view! {
        <button on:click=move |_| { close(); actions::new_note(&v1, ""); }>
            <Icon name="file-plus"/>" New note"</button>
        <button on:click=move |_| { close(); actions::new_drawing(&v2, ""); }>
            <Icon name="drawing"/>" New drawing"</button>
        <button on:click=move |_| { close(); ui.modal.set(Some(Modal::NewFolder { vault: v3.clone(), parent: String::new() })); }>
            <Icon name="folder-plus"/>" New folder"</button>
    }
}

/// An entry's items.
#[component]
fn RowMenu(
    vault: String,
    row: Row,
    writable: bool,
    menu: RwSignal<Option<OpenMenu>>,
    renaming: RwSignal<Option<String>>,
    rename_text: RwSignal<String>,
    expanded: RwSignal<BTreeSet<String>>,
) -> impl IntoView {
    let ui = ui();
    let close = move || menu.set(None);
    let Row {
        key: row_key,
        id: row_id,
        kind,
        path,
        name,
        ..
    } = row;
    let is_folder = kind == EntryKind::Folder;
    let v1 = vault.clone();
    let vd = vault.clone();
    let v2 = vault.clone();
    let v3 = vault.clone();
    let v4 = vault.clone();
    let v5 = vault.clone();
    let p1 = path.clone();
    let pd = path.clone();
    let p2 = path.clone();
    let p3 = path.clone();
    let id1 = row_id.clone();
    let id2 = row_id.clone();
    let id3 = row_id.clone();
    let id4 = row_id.clone();
    view! {
            {(is_folder && writable).then(|| view! {
                <button on:click=move |_| { close(); actions::new_note(&v1, &p1); expanded.update(|s| { s.insert(p1.clone()); }); }>
                    <Icon name="file-plus"/>" New note here"</button>
                <button on:click=move |_| { close(); actions::new_drawing(&vd, &pd); expanded.update(|s| { s.insert(pd.clone()); }); }>
                    <Icon name="drawing"/>" New drawing here"</button>
                <button on:click=move |_| { close(); ui.modal.set(Some(Modal::NewFolder { vault: v2.clone(), parent: p2.clone() })); }>
                    <Icon name="folder-plus"/>" New folder here"</button>
            })}
            {(is_folder && writable && actions::has_custom_order(&vault, &path)).then(|| {
                let (v, p) = (vault.clone(), path.clone());
                view! { <button on:click=move |_| { close(); actions::sort_folder(&v, &p); }>
                    <Icon name="sort"/>" Sort A–Z"</button> }
            })}
            {(kind == EntryKind::Note).then(|| {
                let (v, id) = (v3.clone(), id1.clone().unwrap_or_default());
                let fav = actions::is_favorite(&v, &id);
                // Owners share single notes, as from the note's header.
                let owner = state::step(|c| c.is_owner(&v));
                let share = (v.clone(), id.clone());
                view! {
                    <button on:click=move |_| { close(); actions::toggle_favorite(&v, &id); }>
                        <Icon name="star"/>{if fav { " Remove from favorites" } else { " Add to favorites" }}</button>
                    {owner.then(|| view! {
                        <button on:click=move |_| { close(); ui.modal.set(Some(Modal::ShareNote(share.0.clone(), share.1.clone()))); }>
                            <Icon name="share"/>" Share…"</button>
                    })}
                }
            })}
            {(kind == EntryKind::Attachment).then(|| {
                let (v, id) = (v4.clone(), id2.clone().unwrap_or_default());
                view! { <button on:click=move |_| { close(); let (v, id) = (v.clone(), id.clone()); leptos::task::spawn_local(async move { actions::download_attachment(&v, &id).await }); }>
                    <Icon name="download"/>" Download"</button> }
            })}
            // Excalidraw's and Obsidian's drawing files (synced before
            // notekpr had drawings) become drawings.
            {(writable && matches!(kind, EntryKind::Attachment | EntryKind::Note)
                && (notekpr_core::paths::drawing_path_for(&path).is_some()
                    || row_id.as_ref().is_some_and(|id| crate::drawings::is_other_apps(&vault, id)))).then(|| {
                let (v, id) = (vault.clone(), row_id.clone().unwrap_or_default());
                view! { <button on:click=move |_| {
                    close();
                    let (v, id) = (v.clone(), id.clone());
                    leptos::task::spawn_local(async move { actions::make_drawing_of(&v, &id).await });
                }><Icon name="drawing"/>" Make it a drawing"</button> }
            })}
            {(writable && kind != EntryKind::Attachment).then(|| {
                let (v, id, p) = (vault.clone(), row_id.clone(), path.clone());
                view! { <button on:click=move |_| {
                    close();
                    ui.modal.set(Some(Modal::EntryIcon { vault: v.clone(), id: id.clone(), path: p.clone(), folder: is_folder }));
                }><Icon name="smile"/>" Set icon…"</button> }
            })}
            {writable.then(|| {
                let name = name.clone();
                let key = row_key.clone();
                let vault = v5.clone();
                let vault2 = v5.clone();
                let id_move = id3.clone();
                let id_del = id4.clone();
                let p_del = p3.clone();
                // Notes, drawings and folders; files go with the notes
                // linking to them.
                let to_vault = match kind {
                    EntryKind::Note | EntryKind::Drawing => id3.clone().map(What::Note),
                    EntryKind::Folder => Some(What::Folder(path.clone())),
                    EntryKind::Attachment => None,
                };
                let vault3 = v5.clone();
                let vault4 = v5.clone();
                let to_copy = id3.clone().filter(|_| matches!(kind, EntryKind::Note | EntryKind::Drawing));
                view! {
                    <button on:click=move |_| { close(); rename_text.set(name.clone()); renaming.set(Some(key.clone())); }>
                        <Icon name="edit"/>" Rename"</button>
                    {to_copy.map(|id| view! {
                        <button class="duplicate" on:click=move |_| { close(); actions::duplicate(&vault4, &id); }>
                            <Icon name="copy"/>" Duplicate"</button>
                    })}
                    {id_move.map(|id| view! {
                        <button on:click=move |_| { close(); ui.modal.set(Some(Modal::Move { vault: vault.clone(), id: id.clone() })); }>
                            <Icon name="move"/>" Move to…"</button>
                    })}
                    {to_vault.map(|what| view! {
                        <button class="move-to-vault" on:click=move |_| { close(); ui.modal.set(Some(Modal::MoveToVault { vault: vault3.clone(), what: what.clone() })); }>
                            <Icon name="file-plus"/>" Move to vault…"</button>
                    })}
                    <button class="danger" on:click=move |_| {
                        close();
                        match (&id_del, is_folder) {
                            (_, true) => actions::trash_folder(&vault2, &p_del),
                            (Some(id), false) => actions::trash(&vault2, id),
                            _ => {}
                        }
                    }><Icon name="trash"/>" Move to trash"</button>
                }
            })}
    }
}

#[cfg(test)]
mod tests {
    use super::{At, EDGE, place};

    const W: f64 = 1000.0;
    const H: f64 = 800.0;

    fn button(left: f64, top: f64) -> At {
        At::Below {
            left,
            top,
            right: left + 20.0,
            bottom: top + 20.0,
        }
    }

    #[test]
    fn opens_down_and_right_of_the_pointer() {
        assert_eq!(
            place(At::Pointer(100.0, 200.0), 210.0, 300.0, W, H),
            (100.0, 200.0)
        );
    }

    #[test]
    fn near_the_bottom_or_right_it_opens_up_or_left_of_the_pointer() {
        assert_eq!(
            place(At::Pointer(100.0, 700.0), 210.0, 300.0, W, H),
            (100.0, 400.0)
        );
        assert_eq!(
            place(At::Pointer(900.0, 200.0), 210.0, 300.0, W, H),
            (690.0, 200.0)
        );
        assert_eq!(
            place(At::Pointer(900.0, 700.0), 210.0, 300.0, W, H),
            (690.0, 400.0)
        );
    }

    #[test]
    fn below_a_button_its_right_edge_at_the_buttons() {
        assert_eq!(
            place(button(240.0, 100.0), 210.0, 300.0, W, H),
            (50.0, 122.0)
        );
    }

    #[test]
    fn near_the_bottom_it_opens_above_the_button() {
        // The last entry of a long tree: the whole menu shows, above it.
        assert_eq!(
            place(button(240.0, 760.0), 210.0, 300.0, W, H),
            (50.0, 458.0)
        );
    }

    #[test]
    fn near_the_left_edge_it_opens_rightward_from_the_button() {
        assert_eq!(
            place(button(10.0, 100.0), 210.0, 300.0, W, H),
            (10.0, 122.0)
        );
    }

    #[test]
    fn a_menu_with_no_room_either_way_stays_inside_the_window() {
        // Taller than the room above and below the pointer: moved up to fit.
        assert_eq!(
            place(At::Pointer(100.0, 300.0), 210.0, 600.0, W, H),
            (100.0, 196.0)
        );
        // Taller than the window: from its top edge (the menu scrolls).
        assert_eq!(
            place(button(240.0, 400.0), 210.0, 900.0, W, H),
            (50.0, EDGE)
        );
        // Wider than a phone: from its left edge.
        assert_eq!(
            place(At::Pointer(100.0, 100.0), 400.0, 300.0, 360.0, H),
            (EDGE, 100.0)
        );
    }
}
