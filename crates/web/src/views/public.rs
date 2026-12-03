//! A public note's page (`/p/<id>#<key>`, docs/protocol.md §5.7): the
//! copy its maker's apps put up, checked against its link and decrypted
//! here with the key after `#`, shown in the reading view. Nothing of the
//! app proper starts: no sign-in, no session, no keys, no socket.

use leptos::prelude::*;
use notekpr_core::protocol::PublicCopyResponse;
use notekpr_core::public::{self as links, PublicError, PublicNote, Reader};
use wasm_bindgen::JsCast;

use crate::state::ui;
use crate::{api, render, util};

/// The link in this page's address, if it is a public note's page: its id,
/// and the key after `#` (if the address has one).
pub fn link_in_address() -> Option<(String, Option<String>)> {
    let loc = util::window().location();
    let path = loc.pathname().ok()?;
    let id = path.strip_prefix(links::PAGE_PREFIX)?.trim_end_matches('/');
    if !links::valid_link_id(id) {
        return None;
    }
    let hash = loc.hash().ok().unwrap_or_default();
    let fragment = hash
        .strip_prefix('#')
        .filter(|f| !f.is_empty())
        .map(str::to_string);
    Some((id.to_string(), fragment))
}

#[derive(Clone, PartialEq)]
enum Shown {
    Loading,
    NoKey,
    NotFound,
    Damaged,
    Newer,
    Unreachable,
    Note(Box<PublicNote>, i64),
}

fn reader(id: &str, fragment: &Option<String>) -> Option<Reader> {
    Reader::new(id, fragment.as_deref()?).ok()
}

/// Fetch the copy and open it; `seen`: when the copy shown was put up
/// (nothing changes if it is the same).
async fn fetch(id: &str, fragment: &Option<String>, seen: i64) -> Option<Shown> {
    let Some(r) = reader(id, fragment) else {
        return Some(Shown::NoKey);
    };
    let got = match api::get::<PublicCopyResponse>(&format!("/public/{id}")).await {
        Ok(g) => g,
        Err(e) if e.status == 404 => return Some(Shown::NotFound),
        Err(_) => return (seen == 0).then_some(Shown::Unreachable),
    };
    if got.updated_at == seen {
        return None;
    }
    Some(
        match r.open_copy(&got.verify_key, &got.copy, &got.signature) {
            Ok(n) => Shown::Note(Box::new(n), got.updated_at),
            Err(PublicError::Version(_)) => Shown::Newer,
            Err(_) => Shown::Damaged,
        },
    )
}

#[component]
pub fn PublicPage(id: String, fragment: Option<String>) -> impl IntoView {
    let ui = ui();
    let shown = RwSignal::new(Shown::Loading);
    let link = StoredValue::new((id, fragment));
    let load = move || {
        let (id, fragment) = link.get_value();
        let seen = match shown.get_untracked() {
            Shown::Note(_, at) => at,
            _ => 0,
        };
        leptos::task::spawn_local(async move {
            if let Some(s) = fetch(&id, &fragment, seen).await {
                shown.set(s);
            }
        });
    };
    // Opened the moment it was made, its first copy may be on its way:
    // asked again twice before saying there's nothing.
    {
        let (id, fragment) = link.get_value();
        leptos::task::spawn_local(async move {
            for wait in [0, 3000, 6000] {
                util::sleep(wait).await;
                let Some(s) = fetch(&id, &fragment, 0).await else {
                    return;
                };
                let missing = s == Shown::NotFound;
                if !missing || wait == 6000 {
                    shown.set(s);
                }
                if !missing {
                    return;
                }
            }
        });
    }
    // Back to the page: the note may have changed meanwhile.
    let on_visible = wasm_bindgen::closure::Closure::wrap(Box::new(move || {
        if util::document().visibility_state() == web_sys::VisibilityState::Visible {
            load();
        }
    }) as Box<dyn Fn()>);
    let _ = util::document()
        .add_event_listener_with_callback("visibilitychange", on_visible.as_ref().unchecked_ref());
    on_visible.forget();
    Effect::new(move |_| {
        let prefs = ui.ui_prefs.get();
        if let Some(root) = util::document().document_element() {
            let _ = root.set_attribute("data-theme", &prefs.theme);
        }
    });
    Effect::new(move |_| {
        if let Shown::Note(n, _) = shown.get() {
            util::document().set_title(if n.gone { "notekpr" } else { &n.title });
        }
    });

    let article = NodeRef::<leptos::html::Article>::new();
    let html = Memo::new(move |_| {
        // Diagrams are drawn once their module is there, in the theme's colors.
        ui.content_rev.get();
        ui.ui_prefs.track();
        let Shown::Note(n, _) = shown.get() else {
            return String::new();
        };
        let note = |t: &str| {
            if t.is_empty() {
                Some("self".to_string())
            } else {
                n.file_for(t).map(str::to_string)
            }
        };
        let att = |t: &str| n.file_for(t).map(str::to_string);
        render::to_html(
            without_title(&n.text, &n.title),
            &render::Ctx {
                date_label: &crate::editor::date_label,
                diagram: &|c: &str| {
                    Some(crate::diagrams::drawing(c, crate::diagrams::View::Reading))
                },
                public: true,
                ..render::Ctx::new(&note, &att)
            },
        )
    });
    Effect::new(move |_| {
        let html = html.get();
        let Some(art) = article.get() else { return };
        let art: web_sys::Element = art.into();
        art.set_inner_html(&html);
        let Shown::Note(n, _) = shown.get_untracked() else {
            return;
        };
        show_files(&art, &n, link.get_value());
    });

    let on_click = move |ev: web_sys::MouseEvent| {
        let Some(t) = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        else {
            return;
        };
        // Tasks and tags are the app's; here they're only shown.
        if t.closest("input.task, [data-tag]").ok().flatten().is_some() {
            ev.prevent_default();
            return;
        }
        let Some(a) = t.closest("[data-note]").ok().flatten() else {
            return;
        };
        ev.prevent_default();
        let target = a.get_attribute("data-note").unwrap_or_default();
        if target == "self" {
            if let Some(h) = a.get_attribute("data-heading") {
                scroll_to_heading(&h);
            }
            return;
        }
        let Shown::Note(n, _) = shown.get_untracked() else {
            return;
        };
        if let Some(f) = n.files.get(&target) {
            let name = f.name.clone();
            let (id, fragment) = link.get_value();
            leptos::task::spawn_local(async move {
                if let Some(bytes) = file(&id, &fragment, &target).await {
                    // Never a type the browser would open as a page here.
                    let mime = if util::opens_inline(&name) {
                        util::mime_for(&name)
                    } else {
                        "application/octet-stream"
                    };
                    util::download(&name, mime, &bytes);
                }
            });
        }
    };

    let message = |title: &'static str, text: &'static str| {
        view! {
            <div class="public-message">
                <h1>{title}</h1>
                <p class="muted">{text}</p>
            </div>
        }
        .into_any()
    };
    view! {
        <div class="public-page">
            <main class="public-note">
                {move || match shown.get() {
                    Shown::Loading => view! { <div class="center-fill"><div class="spinner"></div></div> }.into_any(),
                    Shown::NoKey => message(
                        "This link is incomplete",
                        "Its end, after the #, holds the key that opens the note. Ask whoever gave it to you for the whole link.",
                    ),
                    Shown::NotFound => message(
                        "There's nothing here",
                        "The link may have been turned off, or the note isn't public any more.",
                    ),
                    Shown::Damaged => message(
                        "This page can't be opened",
                        "It doesn't match its link: the link may be damaged. Ask whoever gave it to you for it again.",
                    ),
                    Shown::Newer => message(
                        "This page needs a newer notekpr",
                        "It was made by a newer version of notekpr than this server's.",
                    ),
                    Shown::Unreachable => message(
                        "The server can't be reached",
                        "Check your connection, then reload the page.",
                    ),
                    Shown::Note(n, _) if n.gone => message(
                        "This note isn't available",
                        "Its owner took it away, for now or for good.",
                    ),
                    Shown::Note(n, at) => {
                        let icon = match (&n.icon, &n.picture) {
                            (Some(i), _) => Some(view! { <span class="public-icon">{i.clone()}</span> }.into_any()),
                            (None, Some(p)) => Some(view! {
                                <img class="public-icon" alt="" src=notekpr_core::pictures::data_url(&p.mime, &p.data)/>
                            }.into_any()),
                            _ => None,
                        };
                        let when = if n.published_at > 0 { n.published_at } else { at };
                        view! {
                            <h1 class="public-title">{icon}<span>{n.title.clone()}</span></h1>
                            <p class="public-updated muted small">{format!("Updated {}", util::date(when))}</p>
                        }.into_any()
                    }
                }}
                <article class="reading" node_ref=article on:click=on_click
                    class:hidden=move || !matches!(shown.get(), Shown::Note(ref n, _) if !n.gone)></article>
            </main>
            <footer class="public-foot muted small">
                "Shared with "<a href="/">"notekpr"</a>". The server keeps this page encrypted; the key that opens it is in the link."
            </footer>
        </div>
    }
}

/// `text` without its first line if that is a heading saying `title`
/// (the page shows the title already).
fn without_title<'a>(text: &'a str, title: &str) -> &'a str {
    let start = text.len() - text.trim_start_matches(['\n', '\r', ' ']).len();
    let rest = &text[start..];
    let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
    match line.trim_end().strip_prefix("# ") {
        Some(h) if h.trim().eq_ignore_ascii_case(title.trim()) => after,
        _ => text,
    }
}

/// One of the copy's files, checked against its id and decrypted.
async fn file(id: &str, fragment: &Option<String>, file_id: &str) -> Option<Vec<u8>> {
    let ct = api::get_bytes(&format!("/public/{id}/files/{file_id}"))
        .await
        .ok()?;
    reader(id, fragment)?.open_file(file_id, &ct).ok()
}

/// Show the files the reading view embeds: pictures, videos and sounds in
/// place; any other file as a link that downloads it.
fn show_files(art: &web_sys::Element, n: &PublicNote, (id, fragment): (String, Option<String>)) {
    let Ok(embeds) = art.query_selector_all("[data-att]") else {
        return;
    };
    for i in 0..embeds.length() {
        let Some(el) = embeds
            .item(i)
            .and_then(|e| e.dyn_into::<web_sys::Element>().ok())
        else {
            continue;
        };
        let Some(fid) = el.get_attribute("data-att") else {
            continue;
        };
        let Some(f) = n.files.get(&fid) else { continue };
        let name = f.name.clone();
        if !util::shows_in_note(&name) {
            // A file that doesn't show: a link to it, by its name.
            let a = util::document().create_element("a").ok();
            if let Some(a) = a {
                let _ = a.set_attribute("class", "wl");
                let _ = a.set_attribute("href", "#");
                let _ = a.set_attribute("data-note", &fid);
                a.set_text_content(Some(&format!("📎 {name}")));
                let _ = el.replace_with_with_node_1(&a);
            }
            continue;
        }
        let (id, fragment) = (id.clone(), fragment.clone());
        leptos::task::spawn_local(async move {
            if let Some(bytes) = file(&id, &fragment, &fid).await
                && let Some(url) = util::blob_url(&bytes, util::mime_for(&name))
            {
                let _ = el.set_attribute("src", &url);
            }
        });
    }
}

/// Scroll to the heading of the page whose text is `text`.
fn scroll_to_heading(text: &str) {
    let Ok(list) =
        util::document().query_selector_all(".public-note .reading :is(h1, h2, h3, h4, h5, h6)")
    else {
        return;
    };
    let want = text.trim().to_lowercase();
    for i in 0..list.length() {
        if let Some(h) = list
            .item(i)
            .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            && h.text_content().unwrap_or_default().trim().to_lowercase() == want
        {
            h.scroll_into_view();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::without_title;

    #[test]
    fn a_first_heading_saying_the_title_isnt_shown_twice() {
        assert_eq!(
            without_title("# Lisbon 2026\n\nFive days", "Lisbon 2026"),
            "\nFive days"
        );
        assert_eq!(without_title("\n# lisbon 2026\nx", "Lisbon 2026"), "x");
        assert_eq!(without_title("# Other\nx", "Lisbon 2026"), "# Other\nx");
        assert_eq!(
            without_title("## Lisbon 2026\nx", "Lisbon 2026"),
            "## Lisbon 2026\nx"
        );
        assert_eq!(without_title("Text", "Lisbon 2026"), "Text");
    }
}
