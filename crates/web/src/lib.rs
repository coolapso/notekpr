//! notekpr browser client.
//!
//! Written in Rust and compiled to WebAssembly: the same core crate that the
//! server and the CLI use does all cryptography and CRDT merging here,
//! so plaintext and keys never leave the browser.

pub mod actions;
pub mod api;
pub mod ask;
pub mod cache;
pub mod desktop;
pub mod diagrams;
pub mod drawing;
pub mod drawings;
pub mod editor;
pub mod emoji;
pub mod graph;
pub mod homescreen;
pub mod knowledge;
pub mod notion;
pub mod quick;
pub mod render;
pub mod sizes;
pub mod state;
pub mod storage;
pub mod util;
pub mod viewport;
pub mod views;
pub mod width;
pub mod ws;
pub mod zipfile;

use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    if let Some(boot) = util::document().get_element_by_id("boot") {
        boot.remove();
    }
    // A public note's page: the note only, nothing of the app proper (no
    // session, no keys, no socket).
    if let Some((id, fragment)) = views::public::link_in_address() {
        // The window scrolls it, not a pane (style.css).
        if let Some(root) = util::document().document_element() {
            let _ = root.class_list().add_1("public");
        }
        leptos::mount::mount_to_body(move || {
            state::init_ui();
            views::install_code_copy();
            leptos::view! { <views::public::PublicPage id=id fragment=fragment/> }
        });
        return;
    }
    leptos::mount::mount_to_body(|| {
        state::init_ui();
        state::listen_popstate();
        state::start_presence_heartbeat();
        leptos::task::spawn_local(state::boot());
        leptos::view! { <views::App/> }
    });
}
