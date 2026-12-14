//! What needs the layout, done in an animation frame: scrolling the
//! caret into view, and drawing what lies over or under the text (marks,
//! the vim cursor, other people's cursors).

use super::*;

/// The height of a remote cursor's name (`.rc span`: 11px text, line
/// height 1.5).
const NAME_HEIGHT: f64 = 17.0;

/// Room kept above and below the caret when scrolling to it (pixels).
const ABOVE_CARET: f64 = 8.0;
const BELOW_CARET: f64 = 24.0;

impl Editor {
    // ------------------------------------------------------------ measuring

    pub(super) fn request_frame(&self, scroll: bool, cursors: bool) {
        if scroll {
            self.frame_scroll.set(true);
        }
        if cursors {
            self.frame_cursors.set(true);
        }
        if self.frame.get().is_some() {
            return;
        }
        if let Some(cb) = self.frame_cb.borrow().as_ref()
            && let Some(w) = web_sys::window()
            && let Ok(id) = w.request_animation_frame(cb.as_ref().unchecked_ref())
        {
            self.frame.set(Some(id));
        }
    }

    pub(super) fn on_frame(&self) {
        self.frame.set(None);
        if self.frame_scroll.replace(false) {
            self.scroll_caret_into_view();
        }
        if self.frame_cursors.replace(false) {
            self.draw_cursors();
            self.draw_marks();
        }
    }

    /// Scroll up or down so that the caret shows below what covers the top
    /// ([`Host::covered_top`]); on the first line, up to the very top, so
    /// that what is above the text (a note's title) shows too. Then
    /// sideways ([`Editor::follow_caret_sideways`]).
    fn scroll_caret_into_view(&self) {
        let line = self.model(|st| st.doc().line_of(st.selection().head));
        let Some(el) = self.view.borrow().lines.get(line).map(|l| l.el.clone()) else {
            return;
        };
        let scroller = self.scroller();
        let (top, bottom) = self.visible_band(&scroller);
        // The caret's own box: a long paragraph can be taller than the window.
        let r = self
            .caret_rect()
            .unwrap_or_else(|| el.get_bounding_client_rect());
        let y = scroller.scroll_top() as f64;
        if line == 0 && y > 0.0 && r.bottom() + y <= bottom - BELOW_CARET {
            scroller.set_scroll_top(0);
        } else if r.top() < top + ABOVE_CARET {
            scroller.set_scroll_top((y + r.top() - top - ABOVE_CARET).round() as i32);
        } else if r.bottom() > bottom - BELOW_CARET {
            let down = (r.bottom() - (bottom - BELOW_CARET)).min(r.top() - top - ABOVE_CARET);
            scroller.set_scroll_top((y + down).round() as i32);
        }
        self.follow_caret_sideways();
    }

    /// The element the text scrolls in, up and down: the nearest ancestor
    /// that scrolls, or the page.
    pub(super) fn scroller(&self) -> Element {
        let doc = document();
        let page = doc
            .scrolling_element()
            .or_else(|| doc.document_element())
            .expect("a document has an element");
        let Some(w) = web_sys::window() else {
            return page;
        };
        let mut el = self.wrap.parent_element();
        while let Some(e) = el {
            if e.is_same_node(Some(&page)) {
                break;
            }
            if let Ok(Some(cs)) = w.get_computed_style(&e)
                && matches!(
                    cs.get_property_value("overflow-y").as_deref(),
                    Ok("auto" | "scroll")
                )
            {
                return e;
            }
            el = e.parent_element();
        }
        page
    }

    /// Where text shows in `scroller`, top and bottom (viewport pixels):
    /// its box within the window, below what covers it.
    pub(super) fn visible_band(&self, scroller: &Element) -> (f64, f64) {
        let vh = web_sys::window()
            .and_then(|w| w.inner_height().ok())
            .and_then(|v| v.as_f64())
            .unwrap_or(800.0);
        let page = document()
            .scrolling_element()
            .is_some_and(|p| p.is_same_node(Some(scroller)));
        let (top, bottom) = if page {
            (0.0, vh)
        } else {
            let r = scroller.get_bounding_client_rect();
            (r.top().max(0.0), r.bottom().min(vh))
        };
        (top.max(self.host.covered_top()), bottom)
    }

    /// The DOM caret's box (the focus end of the selection), if it has one.
    fn caret_rect(&self) -> Option<web_sys::DomRect> {
        let sel = document().get_selection().ok()??;
        let node = sel.focus_node()?;
        if !self.root.contains(Some(&node)) {
            return None;
        }
        let range = document().create_range().ok()?;
        range.set_start(&node, sel.focus_offset()).ok()?;
        range.collapse_with_to_start(true);
        let r = range.get_bounding_client_rect();
        (r.height() > 0.0).then_some(r)
    }

    /// Scroll sideways so that the caret shows: a long line of code that
    /// doesn't wrap (its block follows, [`Editor::on_code_scroll`]), and the
    /// editor's text when a table makes it wider than the editor. The
    /// browser only does that for caret moves of its own.
    pub(super) fn follow_caret_sideways(&self) {
        let Some(sel) = document().get_selection().ok().flatten() else {
            return;
        };
        let Some(node) = sel.focus_node() else {
            return;
        };
        if !self.root.contains(Some(&node)) {
            return;
        }
        let Ok(range) = document().create_range() else {
            return;
        };
        if range.set_start(&node, sel.focus_offset()).is_err() {
            return;
        }
        range.collapse_with_to_start(true);
        let el = match node.dyn_ref::<Element>() {
            Some(e) => Some(e.clone()),
            None => node.parent_element(),
        };
        let lx = el.and_then(|e| e.closest(".lx").ok().flatten());
        // The line first: scrolling the text then measures where it put the caret.
        for scroller in lx.iter().chain([self.wrap.unchecked_ref::<Element>()]) {
            if scroller.scroll_width() <= scroller.client_width() {
                continue;
            }
            let caret = range.get_bounding_client_rect();
            if caret.height() == 0.0 {
                return;
            }
            let r = scroller.get_bounding_client_rect();
            let margin = 32.0;
            let x = scroller.scroll_left() as f64;
            let to = if caret.right() > r.right() - margin {
                x + caret.right() - (r.right() - margin)
            } else if caret.left() < r.left() + margin {
                (x - (r.left() + margin - caret.left())).max(0.0)
            } else {
                continue;
            };
            scroller.set_scroll_left(to.round() as i32);
        }
    }

    /// The client rectangles of the text from `start` to `end` (byte
    /// offsets), line by line.
    pub(super) fn text_rects(&self, start: usize, end: usize) -> Vec<web_sys::DomRect> {
        let lines = self.model(move |st| {
            let d = st.doc();
            let (first, last) = (d.line_of(start), d.line_of(end));
            (first..=last)
                .map(|l| {
                    let ls = d.line_start(l);
                    let text = d.line(l).to_string();
                    let from = start.saturating_sub(ls).min(text.len());
                    let to = end.saturating_sub(ls).min(text.len());
                    (l, text, from, to)
                })
                .filter(|(_, _, from, to)| from < to)
                .collect::<Vec<_>>()
        });
        let doc = document();
        let mut out = Vec::new();
        for (line, text, from, to) in lines {
            let Some(lv) = self.view.borrow().lines.get(line).map(|l| l.el.clone()) else {
                continue;
            };
            let (sn, so) = dom::offset_to_dom(&lv, &text, from);
            let (en, eo) = dom::offset_to_dom(&lv, &text, to);
            let Ok(range) = doc.create_range() else {
                continue;
            };
            if range.set_start(&sn, so).is_err() || range.set_end(&en, eo).is_err() {
                continue;
            }
            if let Some(rects) = range.get_client_rects() {
                for i in 0..rects.length() {
                    if let Some(r) = rects.get(i)
                        && r.width() > 0.0
                    {
                        out.push(r);
                    }
                }
            }
        }
        out
    }

    fn draw_marks(&self) {
        let marks = self.model(|st| st.marks().to_vec());
        self.marks.set_inner_html("");
        if marks.is_empty() {
            return;
        }
        let base = self.marks.get_bounding_client_rect();
        let doc = document();
        for m in marks {
            for r in self.text_rects(m.start, m.end) {
                let el: HtmlElement = doc.create_element("div").unwrap().unchecked_into();
                el.set_class_name(&format!("hl {}", m.class));
                let _ = el.set_attribute("data-mark", &m.id);
                let style = el.style();
                let _ = style.set_property("left", &format!("{}px", r.left() - base.left()));
                let _ = style.set_property("top", &format!("{}px", r.top() - base.top()));
                let _ = style.set_property("width", &format!("{}px", r.width()));
                let _ = style.set_property("height", &format!("{}px", r.height()));
                let _ = self.marks.append_child(&el);
            }
        }
    }

    /// Vim's cursor outside insert mode: a block over the character under
    /// it (the browser's caret is a line).
    fn draw_vim_cursor(&self, base: &web_sys::DomRect) {
        if !self.has_focus() {
            return;
        }
        let Some(at) = self.model(|st| st.vim_cursor()) else {
            return;
        };
        let Some(r) = self.pos_rect(at) else {
            return;
        };
        let el: HtmlElement = document().create_element("div").unwrap().unchecked_into();
        el.set_class_name("vim-cursor");
        let style = el.style();
        // At the end of a line: as wide as half the line is high.
        let w = if r.width() > 0.0 {
            r.width()
        } else {
            (r.height() / 2.0).round()
        };
        let _ = style.set_property("left", &format!("{}px", r.left() - base.left()));
        let _ = style.set_property("top", &format!("{}px", r.top() - base.top()));
        let _ = style.set_property("width", &format!("{w}px"));
        let _ = style.set_property("height", &format!("{}px", r.height()));
        let _ = self.overlay.append_child(&el);
    }

    fn draw_cursors(&self) {
        let cursors = self.model(|st| {
            let d = st.doc();
            st.cursors()
                .iter()
                .map(|c| {
                    let p = d.floor(c.head);
                    let l = d.line_of(p);
                    (
                        c.name.clone(),
                        c.color.clone(),
                        l,
                        d.line(l).to_string(),
                        p - d.line_start(l),
                    )
                })
                .collect::<Vec<_>>()
        });
        self.overlay.set_inner_html("");
        let base = self.overlay.get_bounding_client_rect();
        let doc = document();
        self.draw_vim_cursor(&base);
        if cursors.is_empty() {
            return;
        }
        let mut drawn = Vec::with_capacity(cursors.len());
        for (name, color, line, text, off) in cursors {
            let Some(lv) = self.view.borrow().lines.get(line).map(|l| l.el.clone()) else {
                continue;
            };
            let (node, o) = dom::offset_to_dom(&lv, &text, off);
            let Ok(range) = doc.create_range() else {
                continue;
            };
            if range.set_start(&node, o).is_err() || range.set_end(&node, o).is_err() {
                continue;
            }
            let mut rect = range.get_bounding_client_rect();
            if rect.height() == 0.0 {
                rect = match node.dyn_ref::<Element>() {
                    Some(el) => el.get_bounding_client_rect(),
                    None => match node.parent_element() {
                        Some(p) => p.get_bounding_client_rect(),
                        None => continue,
                    },
                };
            }
            let el: HtmlElement = doc.create_element("div").unwrap().unchecked_into();
            let top = rect.top() - base.top();
            // The name goes above the cursor, or under it where there is no
            // room above (the text's box clips: it scrolls sideways).
            el.set_class_name(if top < NAME_HEIGHT { "rc below" } else { "rc" });
            let left = rect.left() - base.left();
            let style = el.style();
            let _ = style.set_property("left", &format!("{left}px"));
            let _ = style.set_property("top", &format!("{top}px"));
            let _ = style.set_property("height", &format!("{}px", rect.height().max(16.0)));
            let _ = style.set_property("--c", &color);
            let label: HtmlElement = doc.create_element("span").unwrap().unchecked_into();
            label.set_text_content(Some(&name));
            let _ = el.append_child(&label);
            let _ = self.overlay.append_child(&el);
            drawn.push((el, label, left));
        }
        // A name that would stick out past the text goes left of its cursor
        // (sticking out, it would make the text scroll sideways). All are
        // measured first, so that's one layout.
        let end = self.root.scroll_width() as f64;
        let past: Vec<bool> = drawn
            .iter()
            .map(|(_, label, left)| left + label.offset_width() as f64 > end)
            .collect();
        for ((el, ..), past) in drawn.iter().zip(past) {
            if past {
                let _ = el.class_list().add_1("end");
            }
        }
    }
}
