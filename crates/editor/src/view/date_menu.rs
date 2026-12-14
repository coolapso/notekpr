//! The date menu: the days an `@…` typed before the caret may become.

use super::*;

impl Editor {
    // ------------------------------------------------------------ date menu

    /// Offer the days the `@…` before the caret may become, or stop.
    pub(super) fn update_menu(&self) {
        let query = if self.has_focus() {
            self.model(|st| commands::date_query(st))
        } else {
            None
        };
        if query.is_none() {
            self.menu_closed_at.set(None);
        }
        let Some(q) = query.filter(|q| self.menu_closed_at.get() != Some(q.at)) else {
            self.hide_menu();
            return;
        };
        let today = today();
        let days: Vec<_> = q
            .days
            .iter()
            .map(|&(w, n)| (w, today.add_days(n)))
            .collect();
        let chosen = self
            .menu
            .borrow()
            .as_ref()
            .filter(|m| m.at == q.at)
            .map_or(0, |m| m.chosen)
            .min(days.len() - 1);
        *self.menu.borrow_mut() = Some(DateMenu {
            at: q.at,
            days,
            chosen,
        });
        self.draw_menu();
        self.menu_el.set_hidden(false);
        // Below the `@`, or above it near the end of the note.
        if let Some(r) = self.text_rects(q.at, q.at + 1).first() {
            let base = self.wrap.get_bounding_client_rect();
            let h = f64::from(self.menu_el.offset_height());
            let below = r.bottom() - base.top() + 4.0;
            let top = if below + h > base.height() && r.top() - base.top() > h + 4.0 {
                r.top() - base.top() - h - 4.0
            } else {
                below
            };
            let style = self.menu_el.style();
            let _ = style.set_property("left", &format!("{}px", r.left() - base.left()));
            let _ = style.set_property("top", &format!("{top}px"));
        }
    }

    fn draw_menu(&self) {
        let menu = self.menu.borrow();
        let Some(m) = menu.as_ref() else { return };
        let mut html = String::new();
        for (i, (word, day)) in m.days.iter().enumerate() {
            let on = i == m.chosen;
            html.push_str(&format!(
                "<button type=\"button\" role=\"option\" data-i=\"{i}\" aria-selected=\"{on}\"{}>",
                if on { " class=\"sel\"" } else { "" }
            ));
            let mut w = word.to_string();
            w[..1].make_ascii_uppercase();
            syntax::escape(&w, &mut html);
            html.push_str("<span class=\"dm-date\">");
            syntax::escape(&date_text(*day), &mut html);
            html.push_str("</span></button>");
        }
        self.menu_el.set_inner_html(&html);
    }

    pub(super) fn hide_menu(&self) {
        if self.menu.borrow_mut().take().is_some() {
            self.menu_el.set_hidden(true);
            self.menu_el.set_inner_html("");
        }
    }

    /// A key while the menu is open: choose, pick or close. Whether it was
    /// the menu's.
    pub(super) fn menu_key(&self, ev: &KeyboardEvent) -> bool {
        if self.menu.borrow().is_none()
            || ev.ctrl_key()
            || ev.meta_key()
            || ev.alt_key()
            || ev.shift_key()
        {
            return false;
        }
        match ev.key().as_str() {
            k @ ("ArrowDown" | "ArrowUp") => {
                if let Some(m) = self.menu.borrow_mut().as_mut() {
                    let n = m.days.len();
                    m.chosen = if k == "ArrowDown" {
                        (m.chosen + 1) % n
                    } else {
                        (m.chosen + n - 1) % n
                    };
                }
                self.draw_menu();
                true
            }
            "Enter" | "Tab" => {
                let chosen = self.menu.borrow().as_ref().map_or(0, |m| m.chosen);
                self.pick_date(chosen);
                true
            }
            "Escape" => {
                let at = self.menu.borrow().as_ref().map(|m| m.at);
                self.menu_closed_at.set(at);
                self.hide_menu();
                true
            }
            _ => false,
        }
    }

    /// Put the `i`th day of the menu in place of the `@…` typed.
    pub(super) fn pick_date(&self, i: usize) {
        let Some((at, day)) = self
            .menu
            .borrow()
            .as_ref()
            .and_then(|m| m.days.get(i).map(|d| (m.at, d.1)))
        else {
            return;
        };
        self.hide_menu();
        if let Some(tr) = self.model(move |st| commands::insert_date(st, at, day)) {
            self.dispatch(tr);
        }
    }
}
