//! The DOM events the editor listens to: input, keys (vim's too),
//! the clipboard, drag and drop, and the mouse.

use super::*;

fn is_composition_input(t: &str) -> bool {
    matches!(
        t,
        "insertCompositionText"
            | "deleteCompositionText"
            | "insertFromComposition"
            | "deleteByComposition"
    )
}

/// Input types the editor carries out itself (or refuses) in `beforeinput`.
fn handled_input(t: &str) -> bool {
    matches!(
        t,
        "insertText"
            | "insertReplacementText"
            | "insertParagraph"
            | "insertLineBreak"
            | "insertFromPaste"
            | "insertFromDrop"
            | "insertFromYank"
            | "insertFromPasteAsQuotation"
            | "historyUndo"
            | "historyRedo"
            | "insertHorizontalRule"
            | "insertLink"
    ) || t.starts_with("delete")
        || t.starts_with("format")
        || (t.starts_with("insert") && t.ends_with("List"))
}

/// Ctrl+Alt+0…6 (⌘+Option on macs): a heading level. On macs Option
/// changes the key ("¡", "™", …), so the physical key counts there;
/// elsewhere the key must be the digit itself, so AltGr+0 ("}" on some
/// layouts) still types.
fn heading_level(ev: &KeyboardEvent) -> Option<u8> {
    if !ev.alt_key() || ev.shift_key() {
        return None;
    }
    let level = |s: &str| {
        (s.len() == 1 && "0123456".contains(s))
            .then(|| s.parse().ok())
            .flatten()
    };
    if ev.meta_key() && !ev.ctrl_key() {
        let code = ev.code();
        return level(&ev.key()).or_else(|| code.strip_prefix("Digit").and_then(level));
    }
    if ev.ctrl_key() && !ev.meta_key() && !ev.get_modifier_state("AltGraph") {
        return level(&ev.key());
    }
    None
}

impl Editor {
    // ------------------------------------------------------------ events

    fn listen(
        this: &Rc<Editor>,
        target: &EventTarget,
        name: &'static str,
        f: impl Fn(&Editor, web_sys::Event) + 'static,
    ) {
        Editor::listen_with(this, target, name, false, f);
    }

    /// [`Editor::listen`], in the capture phase if `capture` (for events
    /// that don't bubble, like `scroll`).
    fn listen_with(
        this: &Rc<Editor>,
        target: &EventTarget,
        name: &'static str,
        capture: bool,
        f: impl Fn(&Editor, web_sys::Event) + 'static,
    ) {
        let weak: Weak<Editor> = Rc::downgrade(this);
        let cb = Closure::wrap(Box::new(move |e: web_sys::Event| {
            if let Some(ed) = weak.upgrade() {
                f(&ed, e);
            }
        }) as Box<dyn FnMut(web_sys::Event)>);
        let _ = target.add_event_listener_with_callback_and_bool(
            name,
            cb.as_ref().unchecked_ref(),
            capture,
        );
        this.listeners
            .borrow_mut()
            .push((target.clone(), name, capture, cb));
    }

    pub(super) fn attach(this: &Rc<Editor>) {
        let root: EventTarget = this.root.clone().unchecked_into();
        Editor::listen(this, &root, "beforeinput", |ed, e| {
            ed.on_beforeinput(e.unchecked_into())
        });
        Editor::listen(this, &root, "input", |ed, e| {
            let ie: InputEvent = e.unchecked_into();
            if !ie.is_composing() && ed.ime.borrow().phase == Phase::Idle {
                ed.run_now(|ed| ed.flush_native(None));
            }
        });
        Editor::listen(this, &root, "compositionstart", |ed, _| {
            ed.composition_start()
        });
        Editor::listen(this, &root, "compositionend", |ed, _| ed.composition_end());
        Editor::listen(this, &root, "keydown", |ed, e| {
            let ev: KeyboardEvent = e.unchecked_into();
            // 229: a key the IME handles (Safari sends the key that ends a
            // composition after `compositionend`, not marked as composing).
            if ev.is_composing() || ev.key_code() == 229 {
                return;
            }
            // A player in a line has the focus: the keys are its own.
            let in_widget = ev
                .target()
                .and_then(|t| t.dyn_into::<Element>().ok())
                .is_some_and(|t| t.closest("[data-w]").ok().flatten().is_some());
            if in_widget {
                return;
            }
            ed.run_now(|ed| ed.on_keydown(&ev));
        });
        Editor::listen(this, &root, "copy", |ed, e| {
            ed.run_now(|ed| ed.on_copy(e.unchecked_ref(), false));
        });
        Editor::listen(this, &root, "cut", |ed, e| {
            ed.run_now(|ed| ed.on_copy(e.unchecked_ref(), true));
        });
        Editor::listen(this, &root, "paste", |ed, e| {
            ed.run_now(|ed| ed.on_paste(e.unchecked_ref()));
        });
        Editor::listen(this, &root, "dragstart", |ed, _| {
            ed.run_now(|ed| {
                let sel = ed.read_selection().map(|(a, h)| (a.min(h), a.max(h)));
                ed.view.borrow_mut().drag = sel.filter(|(a, b)| a != b);
            });
        });
        Editor::listen(this, &root, "dragend", |ed, _| {
            ed.run_now(|ed| ed.view.borrow_mut().drag = None);
        });
        Editor::listen(this, &root, "drop", |ed, e| {
            ed.run_now(|ed| ed.on_drop(e.unchecked_ref()));
        });
        Editor::listen(this, &root, "dragover", |_ed, e| e.prevent_default());
        Editor::listen_with(this, &root, "scroll", true, |ed, e| {
            ed.run_now(|ed| ed.on_code_scroll(&e));
        });
        Editor::listen(this, &root, "mousedown", |ed, e| {
            ed.run_now(|ed| ed.on_mousedown(e.unchecked_ref()));
        });
        // A click in a block's preview was handled on mousedown; its own
        // default (a `summary` opening its `details`) would only change a
        // preview that is about to hide.
        Editor::listen(this, &root, "click", |_ed, e| {
            let in_preview = e
                .target()
                .and_then(|t| t.dyn_into::<Element>().ok())
                .and_then(|t| t.closest(".hw, .mb, .dg").ok().flatten())
                .is_some();
            if in_preview {
                e.prevent_default();
            }
        });
        for name in ["focus", "blur"] {
            Editor::listen(this, &root, name, |ed, _| {
                if !ed.run_now(|ed| ed.sync_active()) {
                    ed.defer(DEFER_ACTIVE);
                }
            });
        }
        Editor::listen(this, &root, "blur", |ed, _| {
            ed.op(|ed| ed.hide_menu());
        });
        // A day picked with the mouse; the editor keeps the focus.
        let menu: EventTarget = this.menu_el.clone().unchecked_into();
        Editor::listen(this, &menu, "mousedown", |ed, e| {
            e.prevent_default();
            let i = e
                .target()
                .and_then(|t| t.dyn_into::<Element>().ok())
                .and_then(|t| t.closest("[data-i]").ok().flatten())
                .and_then(|b| b.get_attribute("data-i"))
                .and_then(|i| i.parse::<usize>().ok());
            if let Some(i) = i {
                ed.run_now(|ed| ed.pick_date(i));
            }
        });
        let doc: EventTarget = document().unchecked_into();
        for name in ["pointerup", "pointercancel"] {
            Editor::listen(this, &doc, name, |ed, _| ed.mouse_released());
        }
        Editor::listen(this, &doc, "mousemove", |ed, e| {
            if ed.col_drag.borrow().is_none() {
                return;
            }
            let ev: &MouseEvent = e.unchecked_ref();
            // Released where the page didn't hear it (outside the window).
            if ev.buttons() & 1 == 0 {
                ed.run_now(|ed| ed.col_drag_end());
            } else {
                ed.col_drag_move(ev);
            }
        });
        Editor::listen(this, &doc, "mouseup", |ed, _| {
            if ed.col_drag.borrow().is_some() {
                ed.run_now(|ed| ed.col_drag_end());
            }
        });
        Editor::listen(this, &doc, "selectionchange", |ed, _| {
            if ed.ime.borrow().phase != Phase::Idle {
                return;
            }
            if !ed.run_now(|ed| ed.selection_from_dom()) {
                ed.defer(DEFER_SELECTION);
            }
        });
        if let Some(win) = web_sys::window() {
            let win: EventTarget = win.unchecked_into();
            Editor::listen(this, &win, "resize", |ed, _| {
                ed.op(|ed| ed.request_frame(false, true))
            });
            // A button released outside the window: no pointerup here.
            Editor::listen(this, &win, "blur", |ed, _| ed.mouse_released());
        }
        // Native DOM changes.
        let weak = Rc::downgrade(this);
        let cb = Closure::wrap(Box::new(move |records: js_sys::Array| {
            let Some(ed) = weak.upgrade() else { return };
            {
                let mut recs = ed.records.borrow_mut();
                for r in records.iter() {
                    recs.push(r.unchecked_into());
                }
            }
            if ed.ime.borrow().phase == Phase::Idle {
                ed.run_now(|ed| ed.flush_native(None));
            }
        }) as Box<dyn FnMut(js_sys::Array)>);
        if let Ok(obs) = MutationObserver::new(cb.as_ref().unchecked_ref()) {
            let opts = web_sys::MutationObserverInit::new();
            opts.set_child_list(true);
            opts.set_subtree(true);
            opts.set_character_data(true);
            let _ = obs.observe_with_options(&this.root, &opts);
            *this.observer.borrow_mut() = Some((obs, cb));
        }
        let weak = Rc::downgrade(this);
        let cb = Closure::wrap(Box::new(move |_: js_sys::Array| {
            if let Some(ed) = weak.upgrade() {
                ed.op(|ed| ed.request_frame(false, true));
            }
        }) as Box<dyn FnMut(js_sys::Array)>);
        if let Ok(obs) = web_sys::ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            obs.observe(&this.root);
            *this.resize.borrow_mut() = Some((obs, cb));
        }
        let weak = Rc::downgrade(this);
        *this.frame_cb.borrow_mut() = Some(Closure::wrap(Box::new(move || {
            if let Some(ed) = weak.upgrade() {
                ed.op(|ed| ed.on_frame());
            }
        }) as Box<dyn FnMut()>));
        let weak = Rc::downgrade(this);
        *this.ime_cb.borrow_mut() = Some(Closure::wrap(Box::new(move || {
            if let Some(ed) = weak.upgrade() {
                ed.ime_timer.set(None);
                ed.op(|ed| ed.finish_composition());
            }
        }) as Box<dyn FnMut()>));
    }

    fn on_beforeinput(&self, ev: InputEvent) {
        // Read without an operation: the default must be prevented even in
        // the (impossible) case that one is running.
        let (ro, vim_normal) = self
            .state
            .try_borrow()
            .map(|s| (s.readonly, s.vim.as_ref().is_some_and(|v| !v.insert)))
            .unwrap_or((true, false));
        if ro {
            ev.prevent_default();
            return;
        }
        let it = ev.input_type();
        let phase = self.ime.borrow().phase;
        // Compositions are the browser's (and the IME's): their text is read
        // back from the DOM once they are over.
        if ev.is_composing() || is_composition_input(&it) || phase == Phase::Active {
            return;
        }
        // Right after `compositionend`, input we don't handle ourselves still
        // belongs to the composition (Safari's `insertFromComposition`, which
        // browsers that don't know it report without a type).
        if phase == Phase::Ending && !handled_input(&it) {
            return;
        }
        if vim_normal {
            ev.prevent_default();
            return;
        }
        self.run_now(|ed| ed.before_input(&ev, &it));
    }

    fn target_range(&self, ev: &InputEvent) -> Option<(usize, usize)> {
        let ranges = ev.get_target_ranges();
        let r = ranges.get(0);
        if r.is_undefined() || r.is_null() {
            return None;
        }
        let r: web_sys::StaticRange = r.dyn_into().ok()?;
        let a = self.dom_to_offset(&r.start_container(), r.start_offset())?;
        let b = self.dom_to_offset(&r.end_container(), r.end_offset())?;
        Some((a.min(b), a.max(b)))
    }

    fn before_input(&self, ev: &InputEvent, it: &str) {
        self.settle();
        let dom_sel = self.read_selection().map(|(a, h)| (a.min(h), a.max(h)));
        let (a, b) = self.model(move |st| {
            if let Some((a, b)) = dom_sel {
                st.set_selection(Selection::new(a, b));
            }
            let s = st.selection();
            (s.from(), s.to())
        });
        let data = ev.data().unwrap_or_default();
        let tr = match it {
            "insertText" => {
                ev.prevent_default();
                let today = today();
                self.model(move |st| {
                    st.today = Some(today);
                    commands::type_text(st, a, b, &data)
                })
            }
            "insertReplacementText" => {
                ev.prevent_default();
                let data = ev
                    .data()
                    .or_else(|| {
                        ev.data_transfer()
                            .and_then(|d| d.get_data("text/plain").ok())
                    })
                    .unwrap_or_default();
                let (x, y) = self.target_range(ev).unwrap_or((a, b));
                self.model(move |st| commands::replace(st, x, y, &data, None))
            }
            "insertParagraph" | "insertLineBreak" => {
                ev.prevent_default();
                self.model(|st| commands::newline(st))
            }
            "deleteContentBackward" => {
                ev.prevent_default();
                let t = self.target_range(ev);
                self.model(move |st| commands::delete_backward(st, t))
            }
            "deleteContentForward" => {
                ev.prevent_default();
                let t = self.target_range(ev);
                self.model(move |st| commands::delete_forward(st, t))
            }
            t if t.starts_with("delete") => {
                ev.prevent_default();
                let t = self.target_range(ev);
                self.model(move |st| commands::delete_range(st, t))
            }
            "insertFromPaste"
            | "insertFromDrop"
            | "insertFromYank"
            | "insertFromPasteAsQuotation" => {
                ev.prevent_default();
                let t = ev
                    .data_transfer()
                    .and_then(|d| d.get_data("text/plain").ok());
                t.and_then(|t| {
                    self.model(move |st| {
                        commands::replace(st, a, b, &t.replace("\r\n", "\n"), None)
                    })
                })
            }
            "historyUndo" => {
                ev.prevent_default();
                self.undo();
                None
            }
            "historyRedo" => {
                ev.prevent_default();
                self.redo();
                None
            }
            "formatBold" | "formatItalic" | "formatUnderline" | "formatStrikeThrough" => {
                ev.prevent_default();
                let c = match it {
                    "formatBold" => Command::Bold,
                    "formatItalic" => Command::Italic,
                    _ => Command::Strike,
                };
                self.command_now(c);
                None
            }
            // Rich-text input would put markup into the DOM that isn't the source.
            t if t.starts_with("format")
                || (t.starts_with("insert") && t.ends_with("List"))
                || t == "insertHorizontalRule"
                || t == "insertLink" =>
            {
                ev.prevent_default();
                None
            }
            // Anything else the browser does itself; it is read back from the DOM.
            _ => None,
        };
        if let Some(tr) = tr {
            self.dispatch(tr);
        }
    }

    fn on_keydown(&self, ev: &KeyboardEvent) {
        self.settle();
        if self.menu_key(ev) {
            ev.prevent_default();
            ev.stop_propagation();
            return;
        }
        if self.model(|st| st.vim.is_some()) && self.vim_key(ev) {
            ev.prevent_default();
            return;
        }
        let readonly = self.model(|st| st.readonly);
        let m = ev.ctrl_key() || ev.meta_key();
        let key = ev.key();
        let shift = ev.shift_key();
        let heading = heading_level(ev);
        let cmd = match (m, shift, key.as_str()) {
            _ if heading.is_some() => heading.map(Command::Heading),
            (true, false, "z") | (true, false, "Z") => Some(Command::Undo),
            (true, true, "z") | (true, true, "Z") | (true, false, "y") => Some(Command::Redo),
            (true, false, "b") => Some(Command::Bold),
            (true, false, "i") => Some(Command::Italic),
            (true, false, "k") => Some(Command::Link),
            (true, false, "`") => Some(Command::Code),
            (true, true, _) if key == "~" || ev.code() == "Backquote" => Some(Command::CodeBlock),
            (true, true, "X") | (true, true, "x") => Some(Command::Strike),
            (true, true, "H") | (true, true, "h") => Some(Command::Highlight),
            (true, true, "*") | (true, true, "8") => Some(Command::Bullet),
            (true, true, "&") | (true, true, "7") => Some(Command::Numbered),
            (true, true, "(") | (true, true, "9") => Some(Command::Task),
            (true, true, ">") | (true, true, ".") => Some(Command::Quote),
            (false, _, "Tab") if !readonly => {
                ev.prevent_default();
                let dom_sel = self.read_selection();
                if let Some(tr) = self.model(move |st| {
                    if let Some((a, h)) = dom_sel {
                        st.set_selection(Selection::new(a, h));
                    }
                    commands::tab(st, shift)
                }) {
                    self.dispatch(tr);
                }
                return;
            }
            (true, false, "Enter") => {
                ev.prevent_default();
                if let Some(tr) = self.model(|st| {
                    let line = st.doc().line_of(st.selection().from());
                    commands::toggle_task(st, line)
                }) {
                    self.dispatch(tr);
                }
                return;
            }
            _ => None,
        };
        if let Some(c) = cmd {
            if readonly {
                return;
            }
            ev.prevent_default();
            self.command_now(c);
        }
    }

    fn vim_key(&self, ev: &KeyboardEvent) -> bool {
        let key = ev.key();
        let mods = vim::Mods {
            ctrl: ev.ctrl_key(),
            meta: ev.meta_key(),
            alt: ev.alt_key(),
        };
        let dom_sel = self.read_selection();
        let action = self.model(move |st| {
            let sel = dom_sel.unwrap_or(st.selection().pair());
            st.vim_key(&key, mods, sel)
        });
        let Some(action) = action else { return false };
        self.apply_mode_classes();
        match action {
            vim::Action::Consumed => {}
            vim::Action::Move(a, h) => self.vim_show(a, h),
            vim::Action::Edit {
                from,
                to,
                insert,
                caret,
            } => {
                if let Some(tr) = self.model(move |st| {
                    commands::replace(st, from, to, &insert, Some((caret, caret))).map(|mut t| {
                        t.origin = Origin::Command;
                        t.with_boundary(true, false)
                    })
                }) {
                    self.dispatch(tr);
                }
            }
            vim::Action::Undo => self.undo(),
            vim::Action::Redo => self.redo(),
            vim::Action::Yank(t, caret) => {
                if let Some(w) = web_sys::window() {
                    let _ = w.navigator().clipboard().write_text(&t);
                }
                self.vim_move_to(caret);
            }
            vim::Action::HalfPage { down } => {
                if let Some(to) = self.half_page(down) {
                    self.vim_move_to(to);
                }
            }
            vim::Action::DisplayLines { down, count } => {
                if let Some(to) = self.display_lines(down, count) {
                    self.vim_move_to(to);
                }
            }
            vim::Action::History { back } => self.host.history(back),
        }
        true
    }

    /// Show vim's selection `[a, h)` (its cursor moved).
    fn vim_show(&self, a: usize, h: usize) {
        let sel = self.model(move |st| {
            st.set_selection(Selection::new(a, h));
            st.selection()
        });
        self.place_dom_selection(sel, true);
        self.sync_active();
        self.host.selection_changed(sel.anchor, sel.head);
    }

    /// Vim's cursor moved to `to`.
    fn vim_move_to(&self, to: usize) {
        if let Some((a, h)) = self.model(move |st| st.vim_moved(to)) {
            self.vim_show(a, h);
        }
    }

    /// Ctrl+D / Ctrl+U: scroll half of what shows of the text, and find
    /// where vim's cursor goes with it (the same place on the screen,
    /// unless the text can't scroll that far).
    fn half_page(&self, down: bool) -> Option<usize> {
        let from = self.model(|st| st.vim_cursor())?;
        let c = self.pos_rect(from)?;
        let scroller = self.scroller();
        let (top, bottom) = self.visible_band(&scroller);
        let half = ((bottom - top) / 2.0).round().max(1.0);
        let step = if down { half } else { -half };
        let y0 = scroller.scroll_top();
        scroller.set_scroll_top(y0 + step as i32);
        let scrolled = (scroller.scroll_top() - y0) as f64;
        let root = self.root.get_bounding_client_rect();
        let y = (c.top() + c.height() / 2.0 - scrolled + step).clamp(
            top.max(root.top()) + 2.0,
            (bottom.min(root.bottom()) - 2.0).max(top + 2.0),
        );
        let x = c.left().clamp(
            root.left() + 1.0,
            (root.right() - 1.0).max(root.left() + 1.0),
        );
        let (node, off) = dom::caret_from_point(x, y)?;
        if !self.root.contains(Some(&node)) {
            return None;
        }
        self.dom_to_offset(&node, off)
    }

    /// gj / gk: `count` lines down or up as they show, which only the
    /// browser knows (it moves the DOM caret by lines as laid out).
    fn display_lines(&self, down: bool, count: usize) -> Option<usize> {
        let from = self.model(|st| st.vim_cursor())?;
        self.place_dom_selection(Selection::new(from, from), false);
        let sel = document().get_selection().ok()??;
        let dir = if down { "forward" } else { "backward" };
        for _ in 0..count.min(1000) {
            sel.modify("move", dir, "line").ok()?;
        }
        self.read_selection().map(|(_, h)| h)
    }

    /// The box of the character at `pos`, or of the caret there (at the end
    /// of a line), in viewport pixels.
    pub(super) fn pos_rect(&self, pos: usize) -> Option<web_sys::DomRect> {
        let (line, text, off, end) = self.model(move |st| {
            let d = st.doc();
            let p = d.floor(pos);
            let l = d.line_of(p);
            let text = d.line(l).to_string();
            let off = p - d.line_start(l);
            let end = text[off..]
                .chars()
                .next()
                .map(|c| off + c.len_utf8())
                .unwrap_or(off);
            (l, text, off, end)
        });
        let el = self.view.borrow().lines.get(line).map(|l| l.el.clone())?;
        let doc = document();
        let range = doc.create_range().ok()?;
        let (sn, so) = dom::offset_to_dom(&el, &text, off);
        let (en, eo) = dom::offset_to_dom(&el, &text, end);
        range.set_start(&sn, so).ok()?;
        range.set_end(&en, eo).ok()?;
        if end > off {
            // The character's own box (its first, if it wraps).
            let rects = range.get_client_rects()?;
            if let Some(r) = rects.get(0).filter(|r| r.height() > 0.0 && r.width() > 0.0) {
                return Some(r);
            }
        }
        range.collapse_with_to_start(true);
        let r = range.get_bounding_client_rect();
        if r.height() > 0.0 {
            return Some(r);
        }
        // An empty line has no caret box: the line's start.
        let l = el.get_bounding_client_rect();
        let r = web_sys::DomRect::new_with_x_and_y_and_width_and_height(
            l.left(),
            l.top(),
            0.0,
            l.height().min(1.7 * 16.0),
        )
        .ok()?;
        Some(r)
    }

    fn on_copy(&self, ev: &web_sys::ClipboardEvent, cut: bool) {
        self.settle();
        let Some((a, h)) = self.read_selection() else {
            return;
        };
        let (a, b) = (a.min(h), a.max(h));
        if a == b {
            return;
        }
        ev.prevent_default();
        let text = self.model(move |st| st.doc().slice(a, b).to_string());
        if let Some(dt) = ev.clipboard_data() {
            let _ = dt.set_data("text/plain", &text);
        }
        if cut
            && let Some(tr) = self.model(move |st| {
                commands::replace(st, a, b, "", None).map(|t| t.with_boundary(true, false))
            })
        {
            self.dispatch(tr);
        }
    }

    fn on_paste(&self, ev: &web_sys::ClipboardEvent) {
        ev.prevent_default();
        if self.model(|st| st.readonly) {
            return;
        }
        self.settle();
        let Some(dt) = ev.clipboard_data() else {
            return;
        };
        let dom_sel = self.read_selection();
        let (a, b) = self.model(move |st| {
            if let Some((a, h)) = dom_sel {
                st.set_selection(Selection::new(a.min(h), a.max(h)));
            }
            (st.selection().from(), st.selection().to())
        });
        if let Some(files) = dt.files()
            && files.length() > 0
        {
            let v: Vec<web_sys::File> = (0..files.length()).filter_map(|i| files.get(i)).collect();
            self.host.insert_files(v, a);
            return;
        }
        if let Ok(t) = dt.get_data("text/plain")
            && let Some(tr) = self.model(move |st| commands::paste(st, a, b, &t))
        {
            self.dispatch(tr);
        }
    }

    /// Drops land where they are dropped [W-L7]: text dragged within the
    /// editor moves there, other text and files are inserted there.
    fn on_drop(&self, ev: &web_sys::DragEvent) {
        ev.prevent_default();
        let drag = self.view.borrow_mut().drag.take();
        if self.model(|st| st.readonly) {
            return;
        }
        self.settle();
        let Some(dt) = ev.data_transfer() else { return };
        let at = dom::caret_from_point(ev.client_x() as f64, ev.client_y() as f64)
            .and_then(|(n, o)| self.dom_to_offset(&n, o))
            .unwrap_or_else(|| self.model(|st| st.selection().from()));
        if let Some(files) = dt.files()
            && files.length() > 0
        {
            let v: Vec<web_sys::File> = (0..files.length()).filter_map(|i| files.get(i)).collect();
            self.host.insert_files(v, at);
            return;
        }
        let Ok(text) = dt.get_data("text/plain") else {
            return;
        };
        let tr = self.model(move |st| {
            let text = text.replace("\r\n", "\n");
            let len = st.text().len();
            let at = st.doc().floor(at);
            match drag {
                // Dropped onto itself: nothing to do.
                Some((a, b)) if at >= a && at <= b => None,
                Some((a, b)) if st.doc().slice(a, b) == text => {
                    let cut = ChangeSet::replace(len, a, b, "");
                    let to = cut.map_pos(at, Assoc::Before);
                    let ins = ChangeSet::replace(len - (b - a), to, to, &text);
                    Some(
                        Transaction::new(cut.compose(&ins), Origin::Input)
                            .with_selection(Selection::new(to, to + text.len()))
                            .with_boundary(true, true),
                    )
                }
                _ => commands::paste(st, at, at, &text),
            }
        });
        if let Some(tr) = tr {
            let _ = self.root.focus();
            self.dispatch(tr);
        }
    }

    fn on_mousedown(&self, ev: &MouseEvent) {
        let Some(target) = ev.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
            return;
        };
        let root: &Node = self.root.unchecked_ref();
        let line = dom::root_child(root, target.unchecked_ref());
        let Some(idx) = line.as_ref().and_then(|l| self.line_index(l)) else {
            return;
        };
        let line_active = line
            .as_ref()
            .and_then(|l| l.dyn_ref::<Element>())
            .is_some_and(|l| l.class_list().contains("active"));
        let readonly = self.model(|st| st.readonly);
        // The line on a table column's right: drag it to make the column
        // wider or narrower, double-click it to let the column fit its text
        // again.
        if ev.button() == 0
            && !readonly
            && let Some(cell) = column_edge(&target, ev.client_x())
            && let Some(row) = line.as_ref().and_then(|l| l.dyn_ref::<Element>()).cloned()
            && self.model(|st| st.mode == Mode::Live)
        {
            ev.prevent_default();
            let column = cell_index(&cell);
            if ev.detail() >= 2 {
                self.set_column_width(idx, column, None);
                return;
            }
            let width = cell
                .query_selector(".tc")
                .ok()
                .flatten()
                .map_or(0.0, |tc| tc.get_bounding_client_rect().width());
            let text = self.model(|st| st.text().to_string());
            *self.col_drag.borrow_mut() = Some(ColDrag {
                row,
                text,
                column,
                x: f64::from(ev.client_x()),
                width,
                now: None,
                shown: vec![],
            });
            resizing(true);
            return;
        }
        // The preview of an HTML block, a formula or a diagram (which stands
        // in for its source away from the caret): a link opens, anywhere
        // else puts the caret in the block, which shows its source.
        if let Some(preview) = target.closest(".hw, .mb, .dg").ok().flatten() {
            ev.prevent_default();
            if ev.button() != 0 {
                return;
            }
            // An HTML preview's links are `data-href`; a diagram's are
            // `<a href>` (to web and mail addresses only: crates/diagram)
            // and boxes linked to notes (`internal-link`, as in Obsidian).
            let diagram = preview.class_list().contains("dg");
            let href = target
                .closest(if diagram { "a[href]" } else { "[data-href]" })
                .ok()
                .flatten()
                .filter(|a| preview.contains(Some(a)))
                .and_then(|a| a.get_attribute(if diagram { "href" } else { "data-href" }));
            let new_tab = ev.ctrl_key() || ev.meta_key();
            if let Some(href) = href {
                let href = href.trim();
                let target = if notekpr_core::markdown::is_internal_target(href) {
                    Target::Wiki(notekpr_core::markdown::percent_decode(href))
                } else {
                    Target::Url(href.to_string())
                };
                self.host.open_link(&target, new_tab);
            } else if let Some(note) = diagram.then(|| dom::diagram_note_link(&target)).flatten() {
                self.host.open_link(&Target::Wiki(note), new_tab);
            } else if !line_active
                && let Some(tr) = self.model(move |st| {
                    let b = st.preview_block(idx)?;
                    let doc = st.doc();
                    // A formula's caret goes where it starts (after `$$`),
                    // a diagram's to the start of its code.
                    let at = match st.block(b.start) {
                        Block::Fence { .. } => doc.line_start(b.start + 1),
                        Block::Math { .. } if b.len() > 2 => doc.line_start(b.start + 1),
                        Block::Math { .. } => doc.line_start(b.start) + doc.line(b.start).len(),
                        _ => doc.line_start(b.start),
                    };
                    Some(Transaction::select(doc.len(), Selection::new(at, at)))
                })
            {
                let _ = self.root.focus();
                self.dispatch(tr);
            }
            return;
        }
        if ev.button() == 0 {
            self.mouse_down.set(true);
        }
        if let Some(button) = target.closest(".code-copy").ok().flatten() {
            ev.prevent_default();
            self.settle();
            let text = self.model(move |st| st.code_text(idx));
            if let Some(w) = web_sys::window() {
                let _ = w.navigator().clipboard().write_text(&text);
            }
            flash_copied(&button);
            return;
        }
        if target.class_list().contains("tk") {
            ev.prevent_default();
            if !readonly {
                self.settle();
                if let Some(tr) = self.model(move |st| commands::toggle_task(st, idx)) {
                    self.dispatch(tr);
                }
            }
            return;
        }
        if let Some(link_el) = target.closest("[data-link]").ok().flatten() {
            let follow = ev.ctrl_key() || ev.meta_key() || !line_active || readonly;
            if !follow {
                return;
            }
            let Some(k) = link_el
                .get_attribute("data-link")
                .and_then(|s| s.parse::<usize>().ok())
            else {
                return;
            };
            let target = self.model(move |st| {
                let styled = syntax::style_line(st.doc().line(idx), st.block(idx), &|_| true);
                styled.links.get(k).map(|(_, _, t)| t.clone())
            });
            if let Some(t) = target {
                ev.prevent_default();
                self.host.open_link(&t, ev.ctrl_key() || ev.meta_key());
            }
        }
    }
}
