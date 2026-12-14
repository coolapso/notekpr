//! What the browser changes on its own: edits read back from the DOM
//! (the mutation observer's records, reconciled line by line) and IME
//! compositions.

use super::*;

impl Editor {
    // ------------------------------------------------------------ native edits

    pub(super) fn take_own_records(&self) {
        if let Some((o, _)) = self.observer.borrow().as_ref() {
            let _ = o.take_records();
        }
    }

    pub(super) fn has_damage(&self) -> bool {
        if !self.records.borrow().is_empty() {
            return true;
        }
        let more = match self.observer.borrow().as_ref() {
            Some((o, _)) => o.take_records(),
            None => return false,
        };
        let mut recs = self.records.borrow_mut();
        for r in more.iter() {
            recs.push(r.unchecked_into());
        }
        !recs.is_empty()
    }

    /// Index of a line element (a child of the editor) — `None` for anything
    /// the browser put there itself.
    pub(super) fn line_index(&self, node: &Node) -> Option<usize> {
        let view = self.view.borrow();
        let (mut lo, mut hi) = (0, view.lines.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let m: &Node = view.lines[mid].el.unchecked_ref();
            if m.is_same_node(Some(node)) {
                return Some(mid);
            }
            let pos = m.compare_document_position(node);
            if pos & Node::DOCUMENT_POSITION_FOLLOWING != 0 {
                lo = mid + 1;
            } else if pos & Node::DOCUMENT_POSITION_PRECEDING != 0 {
                hi = mid;
            } else {
                return None;
            }
        }
        None
    }

    /// Take in what the browser changed in the DOM on its own, merged with
    /// `remote` (newer document text that waited for it), and render the
    /// touched lines again so the DOM is ours again.
    pub(super) fn flush_native(&self, remote: Option<String>) {
        self.has_damage();
        let records = std::mem::take(&mut *self.records.borrow_mut());
        let root: &Node = self.root.unchecked_ref();
        let mut touched = BTreeSet::new();
        let mut structural = false;
        for r in &records {
            let t = r.target();
            match t {
                Some(t) if t.is_same_node(Some(root)) => structural = true,
                Some(t) => match dom::root_child(root, &t).and_then(|c| self.line_index(&c)) {
                    Some(i) => {
                        touched.insert(i);
                    }
                    None => structural = true,
                },
                None => {}
            }
        }
        if touched.is_empty() && !structural {
            if let Some(t) = remote {
                self.set_text_now(t, false);
            }
            return;
        }
        let touched: Vec<usize> = touched.into_iter().collect();
        // The DOM's text where it changed.
        let mut caret: Option<(usize, usize)> = None;
        let mut dom_lines: Vec<(usize, String)> = vec![];
        let mut full: Option<String> = None;
        if structural {
            full = Some(dom::full_text(&self.root));
        } else {
            let view = self.view.borrow();
            for &i in &touched {
                dom_lines.push((i, dom::line_text(&view.lines[i].el)));
            }
            drop(view);
            caret = self.dom_caret_line();
        }
        let tr = self.model(move |st| {
            let base = st.text().to_string();
            let doc = st.doc();
            // Browsers put no-break spaces into text they edit natively; make
            // inserted ones spaces, but leave the note's own alone.
            let plain = |s: &str| s.replace('\u{a0}', " ");
            let mut reps: Vec<(usize, usize, String)> = vec![];
            let mut new_lines: Vec<(usize, String)> = vec![];
            match full {
                Some(dom_text) => {
                    let c = ChangeSet::diff(&base, &dom_text);
                    for r in c.replacements() {
                        let ins = plain(r.insert);
                        if base.get(r.from..r.to) != Some(ins.as_str()) {
                            reps.push((r.from, r.to, ins));
                        }
                    }
                }
                None => {
                    for (i, dom_line) in dom_lines {
                        let (ls, line) = (doc.line_start(i), doc.line(i));
                        let c = ChangeSet::diff(line, &dom_line);
                        let mut new_line = String::with_capacity(dom_line.len());
                        let mut pos = 0;
                        for r in c.replacements() {
                            let ins = plain(r.insert);
                            new_line.push_str(&line[pos..r.from]);
                            new_line.push_str(&ins);
                            pos = r.to;
                            if line.get(r.from..r.to) != Some(ins.as_str()) {
                                reps.push((ls + r.from, ls + r.to, ins));
                            }
                        }
                        new_line.push_str(&line[pos..]);
                        new_lines.push((i, new_line));
                    }
                }
            }
            let native = ChangeSet::from_replacements(base.len(), &reps);
            // Where the caret is, in the text with the native edit applied.
            let caret_native = caret.map(|(k, u)| {
                let start = native.map_pos(doc.line_start(k), Assoc::Before);
                let line = new_lines
                    .iter()
                    .find(|(i, _)| *i == k)
                    .map(|(_, l)| l.as_str())
                    .unwrap_or_else(|| doc.line(k));
                start + utf16_to_byte(line, u)
            });
            let end_of_change = native
                .replacements()
                .last()
                .map(|r| native.map_pos(r.to, Assoc::After));
            let (mut tr, after) = merge_native(&base, native, remote);
            let caret = caret_native
                .or(end_of_change)
                .map(|p| after.map_pos(p, Assoc::After));
            tr.selection = caret.map(Selection::cursor);
            if tr.changes.is_empty() {
                tr.selection = tr.selection.or(Some(st.selection()));
            }
            tr
        });
        self.dispatch_with(tr, touched, structural);
    }

    /// The DOM caret as (line index, UTF-16 offset in the line element).
    fn dom_caret_line(&self) -> Option<(usize, usize)> {
        let sel = document().get_selection().ok()??;
        let node = sel.focus_node()?;
        if !self.root.contains(Some(&node)) {
            return None;
        }
        let root: &Node = self.root.unchecked_ref();
        let child = dom::root_child(root, &node)?;
        let i = self.line_index(&child)?;
        let el: &Element = child.unchecked_ref();
        Some((i, dom::prefix_utf16(el, &node, sel.focus_offset())?))
    }

    // ------------------------------------------------------------ composition

    pub(super) fn composition_start(&self) {
        let ending = self.ime.borrow().phase == Phase::Ending;
        if !self.busy.get() {
            self.run_now(|ed| {
                if ending {
                    ed.finish_composition();
                } else if ed.has_damage() {
                    ed.flush_native(None);
                }
            });
        }
        self.ime.borrow_mut().phase = Phase::Active;
    }

    pub(super) fn composition_end(&self) {
        self.ime.borrow_mut().phase = Phase::Ending;
        if self.ime_timer.get().is_none()
            && let Some(cb) = self.ime_cb.borrow().as_ref()
        {
            let id = web_sys::window()
                .and_then(|w| {
                    w.set_timeout_with_callback_and_timeout_and_arguments_0(
                        cb.as_ref().unchecked_ref(),
                        0,
                    )
                    .ok()
                })
                .unwrap_or(0);
            self.ime_timer.set(Some(id));
        }
    }

    /// The composition is over: take in what it typed, merged with the
    /// text that arrived meanwhile, and catch up on what waited for it.
    pub(super) fn finish_composition(&self) {
        let (pending, refresh) = {
            let mut ime = self.ime.borrow_mut();
            if ime.phase == Phase::Idle {
                return;
            }
            ime.phase = Phase::Idle;
            (ime.pending.take(), std::mem::take(&mut ime.refresh))
        };
        if let Some(id) = self.ime_timer.take()
            && let Some(w) = web_sys::window()
        {
            w.clear_timeout_with_handle(id);
        }
        self.flush_native(pending);
        if refresh {
            self.refresh_now();
        }
    }
}
