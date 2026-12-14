//! The editor's host ([`NoteHost`]): what the editor asks of the app
//! for an open note, and putting things into the open editor.

use super::*;

// ------------------------------------------------------------------ editor host

pub struct NoteHost {
    pub vault: String,
    pub note: String,
    /// The note is shared with us individually: the rest of its vault
    /// (linked notes, attachments) is out of reach.
    pub shared: bool,
}

impl NoteHost {
    pub fn new(vault: &str, note: &str) -> Rc<NoteHost> {
        Self::with_mode(vault, note, false)
    }

    pub fn for_shared(vault: &str, note: &str) -> Rc<NoteHost> {
        Self::with_mode(vault, note, true)
    }

    fn with_mode(vault: &str, note: &str, shared: bool) -> Rc<NoteHost> {
        state::step(|c| c.ensure_note_loaded(vault, note));
        step(|c| {
            if let Some(n) = c
                .replicas
                .get_mut(vault)
                .and_then(|r| r.notes.get_mut(note))
                && !n.undo_enabled()
            {
                n.enable_undo_with_clock(|| js_sys::Date::now() as u64);
            }
        });
        Rc::new(NoteHost {
            vault: vault.to_string(),
            note: note.to_string(),
            shared,
        })
    }

    fn path(&self) -> String {
        state::step(|c| c.entry(&self.vault, &self.note))
            .map(|e| e.path)
            .unwrap_or_default()
    }

    fn take(&self, f: impl FnOnce(&mut NoteDoc) -> Option<Vec<u8>>) -> Option<String> {
        step(|c| {
            let n = c.replicas.get_mut(&self.vault)?.notes.get_mut(&self.note)?;
            let u = f(n)?;
            let t = n.text();
            local_update(c, &self.vault, &self.note, u);
            Some(t)
        })
    }
}

impl Host for NoteHost {
    fn edit(&self, base: &str, edits: &[Edit]) -> bool {
        // One edit is one update; refuse what the server could never store
        // rather than block the vault's sync with it.
        let inserted = crate::sizes::inserted_bytes(edits);
        let max = state::max_update_bytes();
        if inserted > crate::sizes::insert_budget(max) {
            error(format!(
                "This is too large to add at once ({}; the server accepts {} per change). Add it in smaller parts, or attach it as a file.",
                util::human_bytes(inserted as u64),
                util::human_bytes(max as u64)
            ));
            return false;
        }
        // The editor's text and the CRDT can differ when remote text arrived
        // during an IME composition: the editor's offsets are then relative to
        // an outdated text. Move simple edits onto the current text, or drop
        // them; either way the editor reloads the note's text afterwards.
        let res = step(|c| {
            let n = c.replicas.get_mut(&self.vault)?.notes.get_mut(&self.note)?;
            let current = n.text();
            let in_sync = current == base;
            let rebased;
            let edits = if in_sync {
                edits
            } else {
                match editor::rebase(base, &current, edits) {
                    Some(e) => {
                        rebased = e;
                        &rebased[..]
                    }
                    None => return Some((None, 0, false)),
                }
            };
            // Out-of-range offsets would make yrs panic.
            if !editor::edits_fit(&current, edits) {
                return Some((None, 0, false));
            }
            Some((n.apply_edits(edits), n.len(), in_sync))
        });
        let Some((update, len, in_sync)) = res else {
            return true;
        };
        if !in_sync {
            util::warn(if update.is_some() {
                "the note changed during text input; the input was moved onto the current text"
            } else {
                "the note changed during text input; the input could not be applied"
            });
        }
        if let Some(u) = update {
            let d = step(|c| {
                local_update(c, &self.vault, &self.note, u);
                state::touch(c, &self.vault, &self.note, len);
                c.content_debounce.clone()
            });
            let ui = state::ui();
            d.run(400, move || ui.content_rev.update(|v| *v += 1));
        }
        in_sync
    }

    fn text(&self) -> Option<String> {
        step(|c| {
            c.replicas
                .get(&self.vault)?
                .notes
                .get(&self.note)
                .map(|n| n.text())
        })
    }

    fn undo(&self) -> Option<String> {
        self.take(|n| n.undo())
    }

    fn redo(&self) -> Option<String> {
        self.take(|n| n.redo())
    }

    fn boundary(&self) {
        step(|c| {
            if let Some(n) = c
                .replicas
                .get_mut(&self.vault)
                .and_then(|r| r.notes.get_mut(&self.note))
            {
                n.undo_boundary();
            }
        });
    }

    fn link_exists(&self, target: &str) -> bool {
        !self.shared && knowledge::link_exists(&self.vault, target)
    }

    fn open_link(&self, target: &Target, _new_tab: bool) {
        match target {
            Target::Url(u) if render::safe_external(u) => {
                let _ = util::window().open_with_url_and_target_and_features(
                    u.trim(),
                    "_blank",
                    "noopener,noreferrer",
                );
            }
            Target::Url(_) => info("Only web and e-mail links can be opened from a note."),
            Target::Wiki(_) if self.shared => {
                info("Only this note is shared with you, not the notes it links to.")
            }
            Target::Wiki(t) => open_wiki(&self.vault, t, &self.path()),
        }
    }

    fn diagram(&self, code: &str) -> Option<crate::editor::Drawing> {
        Some(crate::diagrams::drawing(
            code,
            crate::diagrams::View::Editor,
        ))
    }

    fn image_url(&self, target: &str) -> Option<String> {
        if self.shared {
            return None;
        }
        let id = knowledge::resolve_embed(&self.vault, target)?;
        let cached = if crate::drawings::shows_as_drawing(&self.vault, &id) {
            crate::drawings::cached_preview(&self.vault, &id)
        } else {
            cached_attachment_url(&self.vault, &id)
        };
        if let Some(u) = cached {
            return Some(u);
        }
        let v = self.vault.clone();
        leptos::task::spawn_local(async move {
            if load_embed(&v, &id).await.is_some() {
                let ed = step(|c| {
                    c.editor
                        .as_ref()
                        .filter(|(ev, _, _)| *ev == v)
                        .map(|(_, _, e)| e.clone())
                });
                if let Some(ed) = ed {
                    ed.refresh();
                }
            }
        });
        None
    }

    fn selection_changed(&self, anchor: usize, head: usize) {
        step(|c| c.cursor = Some((anchor, head)));
        step(|c| state::send_presence(c));
        crate::views::comments::selection_changed(&self.vault, &self.note, anchor, head);
    }

    fn insert_files(&self, files: Vec<web_sys::File>, at: usize) {
        if self.shared {
            error("Files can't be added to a note shared with you.");
            return;
        }
        let (v, n) = (self.vault.clone(), self.note.clone());
        // The links go where the files were pasted or dropped, wherever that
        // is once the upload is done.
        let anchor = open_editor(&v, &n).map(|ed| ed.anchor(at));
        leptos::task::spawn_local(async move {
            let embeds = attach_files(&v, &n, files).await;
            insert_embeds_at(&v, &n, &embeds, anchor.as_ref());
        });
    }

    fn covered_top(&self) -> f64 {
        covered_top()
    }

    fn history(&self, back: bool) {
        if let Ok(h) = util::window().history() {
            let _ = if back { h.back() } else { h.forward() };
        }
    }
}

/// Where the open note's text starts to show: below its header and toolbar,
/// which stick to the top of the page.
fn covered_top() -> f64 {
    let doc = util::document();
    [".note-page .note-head", ".note-page .toolbar-wrap"]
        .into_iter()
        .filter_map(|s| doc.query_selector(s).ok().flatten())
        .map(|e| e.get_bounding_client_rect().bottom())
        .fold(0.0, f64::max)
}

/// Scroll the open note's editor to its line at `offset`, at the top of
/// what shows, without focusing it: on a phone that would open the keyboard.
pub fn scroll_to_offset(text: &str, offset: usize) {
    let line = text.get(..offset).map_or(0, |t| t.matches('\n').count());
    let doc = util::document();
    let el = doc
        .query_selector_all(".note-page .ed > .ln")
        .ok()
        .and_then(|lines| lines.item(line as u32))
        .and_then(|n| n.dyn_into::<web_sys::Element>().ok());
    let (Some(el), Some(main)) = (el, doc.query_selector(".main").ok().flatten()) else {
        return;
    };
    let by = el.get_bounding_client_rect().top() - covered_top() - 8.0;
    main.set_scroll_top(main.scroll_top() + by.round() as i32);
}

fn open_editor(vault: &str, note: &str) -> Option<Rc<editor::Editor>> {
    step(|c| {
        c.editor
            .as_ref()
            .filter(|(v, n, _)| v == vault && n == note)
            .map(|(_, _, e)| e.clone())
    })
}

/// Insert links to uploaded files into the note they were added to — only
/// if that note is still the one open (uploads take a while).
pub fn insert_embeds(vault: &str, note: &str, embeds: &[String]) {
    insert_embeds_at(vault, note, embeds, None);
}

/// [`insert_embeds`] at `at` (taken when the files were added) instead of
/// the selection.
fn insert_embeds_at(vault: &str, note: &str, embeds: &[String], at: Option<&editor::Anchor>) {
    if embeds.is_empty() {
        return;
    }
    match open_editor(vault, note) {
        Some(ed) => match at {
            Some(a) => ed.insert_at(a, &embeds.join("\n")),
            None => ed.insert_text(&embeds.join("\n")),
        },
        None => info(format!(
            "Uploaded {}. The note was closed meanwhile; add {} to link it.",
            if embeds.len() == 1 {
                "the file".to_string()
            } else {
                format!("{} files", embeds.len())
            },
            embeds.join(" ")
        )),
    }
}

/// Pick files with a hidden `<input type=file>`.
pub fn pick_files(
    directory: bool,
    accept: &str,
    on_files: impl FnOnce(Vec<web_sys::File>) + 'static,
) {
    let doc = util::document();
    let input: web_sys::HtmlInputElement = doc.create_element("input").unwrap().unchecked_into();
    input.set_type("file");
    input.set_multiple(true);
    if !accept.is_empty() {
        input.set_accept(accept);
    }
    if directory {
        let _ = input.set_attribute("webkitdirectory", "");
    }
    // The listeners keep themselves (and the input) until the picker closes
    // with files ("change") or without ("cancel"), then remove themselves.
    // A browser that doesn't say "cancel" keeps them after a cancel.
    let held: Rc<RefCell<Vec<util::Listener>>> = Rc::default();
    let done = {
        let held = held.clone();
        move || drop(std::mem::take(&mut *held.borrow_mut()))
    };
    let (inp, finish) = (input.clone(), done.clone());
    let mut on_files = Some(on_files);
    let change = util::Listener::new(&input, "change", move |_| {
        finish();
        if let Some(f) = on_files.take() {
            let files: Vec<web_sys::File> = inp
                .files()
                .map(|l| (0..l.length()).filter_map(|i| l.get(i)).collect())
                .unwrap_or_default();
            f(files);
        }
    });
    let cancel = util::Listener::new(&input, "cancel", move |_| done());
    held.borrow_mut().extend([change, cancel]);
    input.click();
}
