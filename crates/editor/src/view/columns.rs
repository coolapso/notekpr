//! Table columns made wider or narrower by dragging the line on a
//! column's right.

use super::*;

/// The table cell (in the live preview) whose right edge `x` is on — where
/// the line that resizes its column is (style.css) — if `target` is in one.
pub(super) fn column_edge(target: &Element, x: i32) -> Option<Element> {
    let cell = target.closest(".ln.table > .td").ok().flatten()?;
    let r = cell.get_bounding_client_rect();
    let x = f64::from(x);
    (x >= r.right() - 3.0 && x <= r.right() + 4.0).then_some(cell)
}

/// Which column of its row a table cell is.
pub(super) fn cell_index(cell: &Element) -> usize {
    let mut k = 0;
    let mut c = cell.previous_element_sibling();
    while let Some(p) = c {
        if p.class_list().contains("td") {
            k += 1;
        }
        c = p.previous_element_sibling();
    }
    k
}

/// The text block of column `column` in a table row's element.
fn column_text(row: &Element, column: usize) -> Option<Element> {
    let cells = row.children();
    (0..cells.length())
        .filter_map(|i| cells.item(i))
        .filter(|c| c.class_list().contains("td"))
        .nth(column)?
        .query_selector(".tc")
        .ok()
        .flatten()
}

/// The line elements of the table that `row` is a row of.
fn table_rows(row: &Element) -> Vec<Element> {
    let is_row = |e: &Element| e.class_list().contains("table");
    let mut first = row.clone();
    while let Some(p) = first.previous_element_sibling().filter(is_row) {
        first = p;
    }
    let mut rows = vec![first.clone()];
    while let Some(n) = rows
        .last()
        .and_then(|r| r.next_element_sibling())
        .filter(is_row)
    {
        rows.push(n);
    }
    rows
}

/// While a column is resized, the whole page shows the resizing cursor
/// (the mouse leaves the line as it drags) and selects no text.
pub(super) fn resizing(on: bool) {
    if let Some(html) = document().document_element() {
        let _ = html.class_list().toggle_with_force("col-resizing", on);
    }
}

impl Editor {
    /// The mouse moved while a column is being resized: show its width,
    /// in each row of its table (the change waits for the button's release).
    pub(super) fn col_drag_move(&self, ev: &MouseEvent) {
        let mut drag = self.col_drag.borrow_mut();
        let Some(d) = drag.as_mut() else {
            return;
        };
        let dx = f64::from(ev.client_x()) - d.x;
        if d.now.is_none() && dx.abs() < 3.0 {
            return;
        }
        let w = (d.width + dx)
            .round()
            .clamp(f64::from(syntax::MIN_COLUMN), f64::from(syntax::MAX_COLUMN))
            as u16;
        if d.now == Some(w) {
            return;
        }
        d.now = Some(w);
        let style = format!("width:{w}px");
        for row in table_rows(&d.row) {
            if let Some(tc) = column_text(&row, d.column) {
                if !d.shown.iter().any(|(e, _)| e == &tc) {
                    d.shown.push((tc.clone(), tc.get_attribute("style")));
                }
                let _ = tc.set_attribute("style", &style);
            }
        }
    }

    /// The mouse button was released after resizing a column: its new
    /// width goes into the note.
    pub(super) fn col_drag_end(&self) {
        let Some(d) = self.col_drag.borrow_mut().take() else {
            return;
        };
        resizing(false);
        let Some(w) = d.now else {
            return;
        };
        let text = d.text;
        let unchanged = self.model(move |st| st.text() == text);
        let idx = self.line_index(d.row.unchecked_ref()).filter(|_| unchanged);
        if !idx.is_some_and(|idx| self.set_column_width(idx, d.column, Some(w))) {
            // Nothing changed: the widths it showed go.
            for (tc, style) in d.shown {
                let _ = match style {
                    Some(s) => tc.set_attribute("style", &s),
                    None => tc.remove_attribute("style"),
                };
            }
        }
    }

    /// Whether it changed anything.
    pub(super) fn set_column_width(&self, idx: usize, column: usize, width: Option<u16>) -> bool {
        self.settle();
        let tr = self.model(move |st| commands::set_column_width(st, idx, column, width));
        let changed = tr.is_some();
        if let Some(tr) = tr {
            self.dispatch(tr);
        }
        changed
    }
}
