//! The DOM view: a `contenteditable` element showing an [`EditorState`].
//!
//! The element contains one `div.ln` per line of the source and nothing
//! else; the text of each is exactly the line's Markdown (syntax characters
//! are styled, and hidden with CSS, never removed). Anything that isn't
//! source text is `contenteditable="false"` with `data-w`.
//!
//! Native input is intercepted in `beforeinput` and turned into a
//! [`Transaction`]. A transaction re-renders only the lines it replaced and
//! the lines whose Markdown block changed — never the whole note. What the
//! browser changes on its own (IME composition, spellcheck, unusual input
//! types) is picked up by a `MutationObserver` and reconciled line by line:
//! the touched lines are read back, the difference becomes a transaction, and
//! the lines are rendered again so no stray markup stays behind.
//!
//! # Borrows and re-entrancy
//!
//! DOM calls can fire events synchronously (focusing, changing
//! `contenteditable`), and host calls can call back into the editor (a host
//! may push new text from inside `edit`). The view is built so that neither
//! can find it half-way through an update:
//!
//! 1. **The state is only borrowed inside [`Editor::model`]**, whose closure
//!    is `'static`: it cannot capture `&self`, so it cannot reach the DOM or
//!    the host. It computes what to do (a transaction, the lines to render)
//!    and returns owned data. DOM work and host calls happen afterwards.
//! 2. **One operation at a time.** Every entry point runs as an operation
//!    ([`Editor::op`], [`Editor::run_now`]). A public method called while
//!    one is in progress (re-entrantly, from a host callback) is queued and
//!    runs right after it; an event fired synchronously by our own DOM calls
//!    (focus, blur, selection changes) is deferred to its end. So the DOM
//!    bookkeeping (`view`) is never touched by two operations at once.
//! 3. **No DOM changes during an IME composition.** Remote text, refreshes
//!    and redraws wait until the composition has ended; the composed text is
//!    then merged with whatever arrived meanwhile (see
//!    [`crate::state::merge_native`]).

mod columns;
mod date_menu;
mod dom;
mod events;
mod measure;
mod native;

pub use dom::{date_label, date_text, diagram_note_link, today};

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::ops::Range;
use std::rc::{Rc, Weak};

use notekpr_core::textdiff::Edit;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{
    Element, EventTarget, HtmlElement, InputEvent, KeyboardEvent, MouseEvent, MutationObserver,
    MutationRecord, Node,
};

use crate::change::{Assoc, ChangeSet};
use crate::commands::{self, Command};
use crate::diagram::Drawing;
use crate::state::{
    Anchor, Applied, EditorState, Mark, Mode, Origin, RemoteCursor, Report, Selection, Transaction,
    merge_native,
};
use crate::syntax::{self, Block, Target};
use crate::text::{LineSplice, utf16_to_byte};
use crate::vim;
use columns::{cell_index, column_edge, resizing};
use dom::{LineJob, Rendered, document};

/// What the editor needs from the application. The editor never calls these
/// while its state is borrowed, and a host may call back into the editor
/// from them (such calls run once the current operation is done).
pub trait Host {
    /// Local edits made on `base` (the editor's text before them), already
    /// applied to the editor's text. Returns `false` if the editor must reload
    /// the document's text: the edits were refused (e.g. too large to sync),
    /// or the document no longer matched `base`.
    fn edit(&self, base: &str, edits: &[Edit]) -> bool;
    /// The document's current text.
    fn text(&self) -> Option<String>;
    fn undo(&self) -> Option<String>;
    fn redo(&self) -> Option<String>;
    /// Start a new undo group.
    fn boundary(&self);
    fn link_exists(&self, target: &str) -> bool;
    fn open_link(&self, target: &Target, new_tab: bool);
    /// Blob URL for an embedded image (or video, audio), if already loaded
    /// (the host loads it otherwise and calls [`Editor::refresh`]).
    fn image_url(&self, target: &str) -> Option<String>;
    /// A diagram (the code of a ```` ```mermaid ```` block) as the host can
    /// draw it now; `None` if it doesn't draw diagrams. While what draws
    /// them loads, [`Drawing::Loading`] (the host calls
    /// [`Editor::refresh`] once it can).
    fn diagram(&self, _code: &str) -> Option<Drawing> {
        None
    }
    fn selection_changed(&self, anchor: usize, head: usize);
    /// Files pasted or dropped at offset `at` (see [`Editor::anchor`] to keep
    /// track of that position while they upload).
    fn insert_files(&self, files: Vec<web_sys::File>, at: usize);
    /// How far down the window the text is covered (by a sticky header or
    /// toolbar, in viewport pixels): the caret is kept below it.
    fn covered_top(&self) -> f64 {
        0.0
    }
    /// Vim's Ctrl+O or Ctrl+I past the note's own jumps: the previous
    /// (`back`) or next place in the application's history.
    fn history(&self, back: bool) {
        let _ = back;
    }
}

struct LineView {
    el: HtmlElement,
    /// Hash of what was rendered into `el` (0: must be rendered).
    hash: u64,
    dynamic: bool,
    /// A line of code: the `--code-w` it was given (its block's widest
    /// line). An opening fence: how far its block is scrolled sideways.
    code_w: u32,
    sx: i32,
}

#[derive(Default)]
struct View {
    lines: Vec<LineView>,
    /// Elements that have the `active` class (the lines of the selection
    /// while focused, and the fences of a code block it is in: their syntax
    /// markers show).
    active: Vec<HtmlElement>,
    active_lines: Vec<Range<usize>>,
    /// Range of an internal drag (text dragged within the editor).
    drag: Option<(usize, usize)>,
    /// The caret's line, focused or not: its index and element, which has
    /// the `cur` class ([`Editor::sync_cur`]).
    cur: Option<(usize, HtmlElement)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// Between `compositionstart` and `compositionend`.
    Active,
    /// After `compositionend`, until the browser's last composition events
    /// are through (Safari sends `deleteCompositionText` and
    /// `insertFromComposition` after `compositionend`).
    Ending,
}

#[derive(Default)]
struct Ime {
    phase: Phase,
    /// The newest document text that arrived during the composition.
    pending: Option<String>,
    /// A refresh was asked for during the composition.
    refresh: bool,
}

const DEFER_SELECTION: u8 = 1;
const DEFER_ACTIVE: u8 = 2;

/// Target, event, capture phase, callback.
type Listener = (
    EventTarget,
    &'static str,
    bool,
    Closure<dyn FnMut(web_sys::Event)>,
);
type Queued = Box<dyn FnOnce(&Editor)>;
type Observer = (MutationObserver, Closure<dyn FnMut(js_sys::Array)>);
type Resize = (web_sys::ResizeObserver, Closure<dyn FnMut(js_sys::Array)>);

pub struct Editor {
    wrap: HtmlElement,
    root: HtmlElement,
    overlay: HtmlElement,
    /// Behind the text: the highlights of [`Mark`]s.
    marks: HtmlElement,
    /// The days `@…` typed before the caret may become, to pick from.
    menu_el: HtmlElement,
    menu: RefCell<Option<DateMenu>>,
    /// The `@` whose menu Escape closed: not offered again until another.
    menu_closed_at: Cell<Option<usize>>,
    host: Rc<dyn Host>,
    /// The document model. Borrowed only inside [`Editor::model`].
    state: RefCell<EditorState>,
    /// DOM bookkeeping. Borrowed only by the operation in progress.
    view: RefCell<View>,
    ime: RefCell<Ime>,
    /// An operation is running.
    busy: Cell<bool>,
    /// [`Editor::model`] is running (checked in debug builds).
    in_model: Cell<bool>,
    /// Calls made while an operation was running.
    queue: RefCell<VecDeque<Queued>>,
    /// Events that arrived while an operation was running.
    deferred: Cell<u8>,
    /// Mutation records seen by the observer callback but not handled yet.
    records: RefCell<Vec<MutationRecord>>,
    observer: RefCell<Option<Observer>>,
    /// Redraws the overlays when the text's size changes (wrapping,
    /// images loading).
    resize: RefCell<Option<Resize>>,
    listeners: RefCell<Vec<Listener>>,
    /// Pending animation frame (cursor drawing, scrolling) and its callback.
    frame: Cell<Option<i32>>,
    frame_cb: RefCell<Option<Closure<dyn FnMut()>>>,
    frame_scroll: Cell<bool>,
    frame_cursors: Cell<bool>,
    /// Timer that finishes a composition, and its callback.
    ime_timer: Cell<Option<i32>>,
    ime_cb: RefCell<Option<Closure<dyn FnMut()>>>,
    destroyed: Cell<bool>,
    /// The primary mouse button is down in the editor: which lines show
    /// their Markdown waits until it is released. Showing a line's markers
    /// moves its text, which would leave a drag that started there
    /// selecting nothing.
    mouse_down: Cell<bool>,
    /// A table column being made wider or narrower with the mouse.
    col_drag: RefCell<Option<ColDrag>>,
}

/// A table column being resized: dragging the line on its right.
struct ColDrag {
    /// The row it started on (its line element), and the text then: if
    /// that changed meanwhile (someone else's edit), the change is dropped,
    /// as the table may not be where it was.
    row: Element,
    text: String,
    column: usize,
    /// Where the mouse went down, and the column's width then.
    x: f64,
    width: f64,
    /// The width it shows now; `None` until the mouse moves.
    now: Option<u16>,
    /// The column's text blocks given that width, and their style before.
    shown: Vec<(Element, Option<String>)>,
}

/// The date menu, open: where its `@` is, the days offered (word, day),
/// and the one chosen.
struct DateMenu {
    at: usize,
    days: Vec<(&'static str, notekpr_core::dates::Date)>,
    chosen: usize,
}

impl Editor {
    /// Build an editor inside `container` (which should be empty).
    pub fn new(
        container: &Element,
        text: String,
        host: Rc<dyn Host>,
        mode: Mode,
        readonly: bool,
        vim: bool,
    ) -> Rc<Editor> {
        let doc = document();
        let el = |class: &str| -> HtmlElement {
            let e: HtmlElement = doc.create_element("div").unwrap().unchecked_into();
            e.set_class_name(class);
            e
        };
        let (wrap, root, overlay) = (el("ed-wrap"), el("ed"), el("ed-cursors"));
        let marks = el("ed-marks");
        let _ = marks.set_attribute("aria-hidden", "true");
        let menu_el = el("ed-menu");
        menu_el.set_hidden(true);
        let _ = menu_el.set_attribute("role", "listbox");
        let _ = menu_el.set_attribute("aria-label", "Dates");
        let _ = root.set_attribute("spellcheck", "true");
        let _ = root.set_attribute("autocapitalize", "sentences");
        let _ = root.set_attribute("role", "textbox");
        let _ = root.set_attribute("aria-multiline", "true");
        let _ = root.set_attribute("aria-label", "Note text");
        let _ = overlay.set_attribute("aria-hidden", "true");
        let _ = wrap.append_child(&marks);
        let _ = wrap.append_child(&root);
        let _ = wrap.append_child(&overlay);
        let _ = wrap.append_child(&menu_el);
        let _ = container.append_child(&wrap);
        let mut st = EditorState::new(text);
        st.mode = mode;
        st.readonly = readonly;
        st.vim = vim.then(vim::Vim::default);
        let ed = Rc::new(Editor {
            wrap,
            root,
            overlay,
            marks,
            menu_el,
            menu: RefCell::new(None),
            menu_closed_at: Cell::new(None),
            host,
            state: RefCell::new(st),
            view: RefCell::new(View::default()),
            ime: RefCell::new(Ime::default()),
            busy: Cell::new(false),
            in_model: Cell::new(false),
            queue: RefCell::new(VecDeque::new()),
            deferred: Cell::new(0),
            records: RefCell::new(vec![]),
            observer: RefCell::new(None),
            resize: RefCell::new(None),
            listeners: RefCell::new(vec![]),
            frame: Cell::new(None),
            frame_cb: RefCell::new(None),
            frame_scroll: Cell::new(false),
            frame_cursors: Cell::new(false),
            ime_timer: Cell::new(None),
            ime_cb: RefCell::new(None),
            destroyed: Cell::new(false),
            mouse_down: Cell::new(false),
            col_drag: RefCell::new(None),
        });
        ed.op(|ed| {
            ed.apply_mode_classes();
            ed.render_all();
        });
        Editor::attach(&ed);
        ed
    }

    // ------------------------------------------------------------ discipline

    /// Run `f` with the state borrowed. `f` is `'static`, so it can't reach
    /// the DOM or the host through `self`; it returns what the caller then
    /// does with them.
    fn model<R: 'static>(&self, f: impl FnOnce(&mut EditorState) -> R + 'static) -> R {
        debug_assert!(!self.in_model.get(), "editor state borrowed re-entrantly");
        self.in_model.set(true);
        let r = f(&mut self.state.borrow_mut());
        self.in_model.set(false);
        r
    }

    /// Run `f` as an operation now, or queue it if one is in progress.
    fn op(&self, f: impl FnOnce(&Editor) + 'static) {
        if self.destroyed.get() {
            return;
        }
        if self.busy.get() {
            self.queue.borrow_mut().push_back(Box::new(f));
            return;
        }
        self.busy.set(true);
        f(self);
        self.finish_op();
    }

    /// Run `f` as an operation now, if none is in progress (event handlers:
    /// they must act synchronously, e.g. to prevent the default). Returns
    /// whether it ran.
    fn run_now(&self, f: impl FnOnce(&Editor)) -> bool {
        if self.destroyed.get() || self.busy.get() {
            return false;
        }
        self.busy.set(true);
        f(self);
        self.finish_op();
        true
    }

    fn finish_op(&self) {
        loop {
            if self.destroyed.get() {
                self.queue.borrow_mut().clear();
                break;
            }
            let d = self.deferred.replace(0);
            if d & DEFER_SELECTION != 0 {
                self.selection_from_dom();
            } else if d & DEFER_ACTIVE != 0 {
                self.sync_active();
            }
            let next = self.queue.borrow_mut().pop_front();
            match next {
                Some(f) => f(self),
                None if self.deferred.get() == 0 => break,
                None => {}
            }
        }
        self.busy.set(false);
    }

    fn defer(&self, what: u8) {
        self.deferred.set(self.deferred.get() | what);
    }

    // ------------------------------------------------------------ public API

    pub fn element(&self) -> &HtmlElement {
        &self.root
    }

    pub fn text(&self) -> String {
        self.state.borrow().text().to_string()
    }

    pub fn selection(&self) -> (usize, usize) {
        self.state.borrow().selection().pair()
    }

    pub fn has_focus(&self) -> bool {
        document()
            .active_element()
            .is_some_and(|e| e.is_same_node(Some(self.root.unchecked_ref())))
    }

    pub fn set_mode(&self, mode: Mode) {
        self.op(move |ed| {
            ed.model(move |st| st.mode = mode);
            ed.apply_mode_classes();
            ed.request_frame(false, true);
        });
    }

    pub fn set_readonly(&self, ro: bool) {
        self.op(move |ed| {
            ed.model(move |st| st.readonly = ro);
            ed.apply_mode_classes();
        });
    }

    pub fn set_vim(&self, on: bool) {
        self.op(move |ed| {
            // Called on every preference change: keep the current vim state.
            let changed = ed.model(move |st| {
                if st.vim.is_some() == on {
                    return false;
                }
                st.vim = on.then(vim::Vim::default);
                true
            });
            if changed {
                ed.apply_mode_classes();
                ed.request_frame(false, true);
            }
        });
    }

    pub fn focus(&self) {
        self.op(|ed| {
            let _ = ed.root.focus();
            let sel = ed.model(|st| st.selection());
            ed.place_dom_selection(sel, true);
            ed.sync_active();
        });
    }

    /// Select `[anchor, head)` and scroll the caret into view. For vim,
    /// a jump: Ctrl+O comes back.
    pub fn set_selection(&self, anchor: usize, head: usize) {
        self.op(move |ed| {
            let sel = ed.model(move |st| {
                let from = st.selection().head;
                if st.doc().line_of(from) != st.doc().line_of(st.doc().floor(head)) {
                    st.vim_jumped(from);
                }
                st.set_selection(Selection::new(anchor, head));
                st.selection()
            });
            ed.place_dom_selection(sel, true);
            ed.sync_active();
        });
    }

    /// Scroll the caret back into view: what shows of the window got
    /// smaller (an on-screen keyboard opened over the text).
    pub fn reveal_caret(&self) {
        self.op(|ed| ed.request_frame(true, false));
    }

    /// Render the lines whose look depends on the host again (link targets
    /// or images changed).
    pub fn refresh(&self) {
        self.op(|ed| {
            if ed.ime.borrow().phase != Phase::Idle {
                ed.ime.borrow_mut().refresh = true;
                return;
            }
            ed.refresh_now();
        });
    }

    /// Replace the selection with `s` (e.g. links to uploaded files).
    /// The page's styles for code blocks changed (long lines wrap or not):
    /// lay the blocks out again.
    pub fn code_styles_changed(&self) {
        self.op(|ed| {
            let n = ed.view.borrow().lines.len();
            ed.code_layout((0..n).collect());
        });
    }

    pub fn insert_text(&self, s: &str) {
        let s = s.to_string();
        self.op(move |ed| {
            ed.settle();
            if let Some(tr) = ed.model(move |st| commands::insert_text(st, &s)) {
                ed.dispatch(tr);
            }
        });
    }

    /// Track offset `at` across later changes (where to put the links of
    /// files that are still uploading). Safe to call at any time.
    pub fn anchor(&self, at: usize) -> Anchor {
        self.model(move |st| st.anchor(at))
    }

    /// Insert `s` at an anchor taken from this editor (at the selection if it
    /// came from another one). The selection is not moved there.
    pub fn insert_at(&self, anchor: &Anchor, s: &str) {
        let (a, s) = (anchor.clone(), s.to_string());
        self.op(move |ed| {
            ed.settle();
            let tr = ed.model(move |st| {
                let at = st.anchor_pos(&a).unwrap_or(st.selection().from());
                let mut tr = commands::replace(st, at, at, &s, None)?;
                tr.selection = None;
                tr.scroll = false;
                Some(tr)
            });
            if let Some(tr) = tr {
                ed.dispatch(tr);
            }
        });
    }

    /// Replace the whole text with a new version produced elsewhere (remote
    /// edits, undo). The selection is mapped through the change; with
    /// `caret_to_change` (undo/redo) it moves to the change instead.
    pub fn set_text(&self, new_text: String, caret_to_change: bool) {
        self.op(move |ed| ed.set_text_now(new_text, caret_to_change));
    }

    pub fn command(&self, cmd: Command) {
        self.op(move |ed| ed.command_now(cmd));
    }

    pub fn set_remote_cursors(&self, cursors: Vec<RemoteCursor>) {
        self.op(move |ed| {
            ed.model(move |st| st.set_cursors(cursors));
            ed.request_frame(false, true);
        });
    }

    /// Highlight these ranges (replacing earlier ones). They follow edits
    /// until set again.
    pub fn set_marks(&self, marks: Vec<Mark>) {
        self.op(move |ed| {
            ed.model(move |st| st.set_marks(marks));
            ed.request_frame(false, true);
        });
    }

    /// Ids of the highlighted ranges around offset `pos`.
    pub fn marks_at(&self, pos: usize) -> Vec<String> {
        self.model(move |st| st.marks_at(pos))
    }

    /// Where a highlighted range is now (byte offsets), if it still is.
    pub fn mark_range(&self, id: &str) -> Option<(usize, usize)> {
        let id = id.to_string();
        self.model(move |st| {
            st.marks()
                .iter()
                .find(|m| m.id == id)
                .map(|m| (m.start, m.end))
        })
    }

    /// Remove the editor from the page and stop listening.
    pub fn destroy(&self) {
        self.op(|ed| {
            ed.teardown();
            ed.wrap.remove();
        });
    }

    // ------------------------------------------------------------ rendering

    fn apply_mode_classes(&self) {
        let (c, editable) = self.model(|st| {
            let mut c = String::from("ed");
            c.push_str(if st.mode == Mode::Source {
                " source"
            } else {
                " live"
            });
            if st.readonly {
                c.push_str(" readonly");
            }
            if let Some(v) = &st.vim {
                c.push_str(if v.insert {
                    " vim vim-insert"
                } else {
                    " vim vim-normal"
                });
            }
            (c, if st.readonly { "false" } else { "true" })
        });
        // Changing a focused element can fire focus/blur synchronously; they
        // are deferred until this operation is done.
        self.root.set_class_name(&c);
        if self.root.get_attribute("contenteditable").as_deref() != Some(editable) {
            let _ = self.root.set_attribute("contenteditable", editable);
        }
    }

    fn render_jobs(&self, jobs: Vec<LineJob>) -> Vec<Rendered> {
        let host = &self.host;
        let links = |t: &str| host.link_exists(t);
        let images = |t: &str| host.image_url(t);
        let diagrams = |code: &str| host.diagram(code);
        jobs.into_iter()
            .map(|j| dom::render_line(j, &links, &images, &diagrams))
            .collect()
    }

    /// Build every line (a new editor).
    fn render_all(&self) {
        let jobs = self.model(|st| {
            (0..st.doc().line_count())
                .map(|i| LineJob {
                    idx: i,
                    text: st.doc().line(i).to_string(),
                    block: st.block(i).clone(),
                    preview: st.preview(i),
                })
                .collect::<Vec<_>>()
        });
        let rendered = self.render_jobs(jobs);
        let mut html = String::new();
        for r in &rendered {
            html.push_str("<div class=\"");
            html.push_str(&r.class);
            html.push_str("\">");
            html.push_str(&r.html);
            html.push_str("</div>");
        }
        self.root.set_inner_html(&html);
        let kids = self.root.children();
        let mut view = self.view.borrow_mut();
        view.lines = rendered
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                let el = kids.item(i as u32)?;
                dom::fill_widget(&el, r);
                Some(LineView {
                    el: el.unchecked_into(),
                    hash: r.hash,
                    dynamic: r.dynamic,
                    code_w: 0,
                    sx: 0,
                })
            })
            .collect();
        view.active.clear();
        view.active_lines.clear();
        let n = view.lines.len();
        drop(view);
        self.take_own_records();
        self.code_layout((0..n).collect());
    }

    /// Bring the DOM in line with an applied transaction: replace the
    /// spliced line elements and render the given lines (sorted by index).
    fn patch(&self, splices: &[LineSplice], rendered: Vec<Rendered>, active: &[Range<usize>]) {
        let active = |i: usize| active.iter().any(|r| r.contains(&i));
        let touched: Vec<usize> = rendered
            .iter()
            .map(|r| r.idx)
            .chain(splices.iter().flat_map(|sp| sp.new_range()))
            .collect();
        let doc = document();
        let mut view = self.view.borrow_mut();
        let find = |idx: usize| rendered.binary_search_by_key(&idx, |r| r.idx).ok();
        for sp in splices.iter().rev() {
            let keep = sp.old.min(sp.new);
            let old_end = (sp.old_start + sp.old).min(view.lines.len());
            let from = (sp.old_start + keep).min(old_end);
            for lv in &view.lines[from..old_end] {
                lv.el.remove();
            }
            let mut new_views = Vec::with_capacity(sp.new - keep);
            if sp.new > keep {
                // Parse the new lines in one go.
                let mut html = String::new();
                let range = sp.new_start + keep..sp.new_start + sp.new;
                for idx in range.clone() {
                    let r = find(idx).map(|k| &rendered[k]);
                    html.push_str("<div class=\"");
                    html.push_str(&dom::class_with(
                        r.map(|r| r.class.as_ref()).unwrap_or("ln"),
                        active(idx),
                    ));
                    html.push_str("\">");
                    html.push_str(r.map(|r| r.html.as_str()).unwrap_or("<br>"));
                    html.push_str("</div>");
                }
                let tpl: web_sys::HtmlTemplateElement =
                    doc.create_element("template").unwrap().unchecked_into();
                tpl.set_inner_html(&html);
                let frag = tpl.content();
                let kids = frag.children();
                for (k, idx) in range.enumerate() {
                    if let Some(el) = kids.item(k as u32) {
                        let r = find(idx).map(|k| &rendered[k]);
                        if let Some(r) = r {
                            dom::fill_widget(&el, r);
                        }
                        new_views.push(LineView {
                            el: el.unchecked_into(),
                            hash: r.map(|r| r.hash).unwrap_or(0),
                            dynamic: r.is_some_and(|r| r.dynamic),
                            code_w: 0,
                            sx: 0,
                        });
                    }
                }
                let before: Option<Node> = view
                    .lines
                    .get(old_end)
                    .map(|lv| lv.el.clone().unchecked_into());
                let _ = self.root.insert_before(&frag, before.as_ref());
            }
            view.lines.splice(from..old_end, new_views);
        }
        for r in rendered {
            let Some(lv) = view.lines.get_mut(r.idx) else {
                continue;
            };
            if lv.hash != r.hash {
                lv.el
                    .set_class_name(&dom::class_with(&r.class, active(r.idx)));
                lv.el.set_inner_html(&r.html);
                dom::fill_widget(&lv.el, &r);
                lv.hash = r.hash;
            }
            lv.dynamic = r.dynamic;
        }
        drop(view);
        self.take_own_records();
        self.code_layout(touched);
    }

    /// Long lines of code that don't wrap scroll sideways, the lines of a
    /// block together. Give the lines of the blocks the `touched` lines are
    /// in the width of their block's longest line (`--code-w`, measured: so
    /// that all of them can scroll as far) and the block's scroll position
    /// (new lines start at the left). Blocks that wrap are left alone.
    fn code_layout(&self, mut touched: Vec<usize>) {
        touched.sort_unstable();
        touched.dedup();
        let blocks = self.model(move |st| {
            let n = st.doc().line_count();
            let mut out = Vec::new();
            let mut done = 0;
            for i in touched {
                if i < done {
                    continue;
                }
                let Some((open, close)) = st.code_block(i) else {
                    continue;
                };
                let end = close.unwrap_or(n);
                out.push((open, end));
                done = end + 1;
            }
            out
        });
        let win = web_sys::window();
        let mut view = self.view.borrow_mut();
        for (open, end) in blocks {
            let lines = view.lines.get(open + 1..end).unwrap_or_default();
            let parts: Vec<Option<Element>> = lines.iter().map(|lv| code_part(&lv.el)).collect();
            // Whether the block scrolls (doesn't wrap) is up to CSS.
            let scrolls = parts.iter().flatten().next().is_some_and(|lx| {
                win.as_ref()
                    .and_then(|w| w.get_computed_style(lx).ok().flatten())
                    .and_then(|s| s.get_property_value("overflow-x").ok())
                    .is_some_and(|o| o != "visible")
            });
            if !scrolls {
                continue;
            }
            // The text's own width: indentation and text don't stretch.
            let width = parts
                .iter()
                .flatten()
                .map(|lx| {
                    let kids = lx.children();
                    (0..kids.length())
                        .filter_map(|k| kids.item(k))
                        .filter(|k| !k.has_attribute("data-w"))
                        .map(|k| k.unchecked_into::<HtmlElement>().offset_width())
                        .sum::<i32>()
                })
                .max()
                .unwrap_or(0)
                .max(0) as u32;
            let sx = view.lines.get(open).map_or(0, |l| l.sx);
            for lv in view.lines.get_mut(open + 1..end).into_iter().flatten() {
                if lv.code_w != width {
                    let _ = lv
                        .el
                        .style()
                        .set_property("--code-w", &format!("{width}px"));
                    lv.code_w = width;
                }
                set_code_scroll(&lv.el, sx);
            }
        }
    }

    /// A line of code scrolled sideways: scroll the rest of its block with it.
    fn on_code_scroll(&self, ev: &web_sys::Event) {
        let Some(lx) = ev
            .target()
            .and_then(|t| t.dyn_into::<Element>().ok())
            .filter(|e| e.class_list().contains("lx"))
        else {
            return;
        };
        let root: &Node = self.root.unchecked_ref();
        let Some(idx) = dom::root_child(root, lx.unchecked_ref()).and_then(|l| self.line_index(&l))
        else {
            return;
        };
        let Some((open, end)) = self.model(move |st| {
            let n = st.doc().line_count();
            st.code_block(idx).map(|(o, c)| (o, c.unwrap_or(n)))
        }) else {
            return;
        };
        let x = lx.scroll_left();
        let mut view = self.view.borrow_mut();
        if let Some(lv) = view.lines.get_mut(open) {
            lv.sx = x;
        }
        for (i, lv) in view.lines.iter().enumerate().take(end).skip(open + 1) {
            if i != idx {
                set_code_scroll(&lv.el, x);
            }
        }
    }

    /// Put every line element back as the editor's only children, in order
    /// (after the browser added or removed nodes of its own).
    fn repair_structure(&self) {
        let arr = js_sys::Array::new();
        for lv in &self.view.borrow().lines {
            arr.push(&lv.el);
        }
        self.root.replace_children_with_node(&arr);
        self.take_own_records();
    }

    fn refresh_now(&self) {
        self.settle();
        let dynamic: Vec<usize> = {
            let view = self.view.borrow();
            (0..view.lines.len())
                .filter(|&i| view.lines[i].dynamic)
                .collect()
        };
        if dynamic.is_empty() {
            return;
        }
        let (jobs, sel, sel_lines) = self.model(move |st| {
            let jobs = dynamic
                .into_iter()
                .filter(|&i| i < st.doc().line_count())
                .map(|i| LineJob {
                    idx: i,
                    text: st.doc().line(i).to_string(),
                    block: st.block(i).clone(),
                    preview: st.preview(i),
                })
                .collect::<Vec<_>>();
            let s = st.selection();
            (
                jobs,
                s,
                st.doc().line_of(s.from())..st.doc().line_of(s.to()) + 1,
            )
        });
        let focused = self.has_focus();
        let rendered = self.render_jobs(jobs);
        let touches_caret = focused
            && rendered.iter().any(|r| {
                sel_lines.contains(&r.idx)
                    && self.view.borrow().lines.get(r.idx).map(|l| l.hash) != Some(r.hash)
            });
        let active = self.view.borrow().active_lines.clone();
        self.patch(&[], rendered, &active);
        if touches_caret {
            // Not the user's doing (an image loaded, links changed): don't scroll.
            self.place_dom_selection(sel, false);
        }
        self.sync_active();
        self.request_frame(false, true);
    }

    // ------------------------------------------------------------ transactions

    /// Apply a transaction: state, then the host, then the DOM.
    fn dispatch(&self, tr: Transaction) {
        self.dispatch_with(tr, vec![], false);
    }

    /// `force`: lines (of the old document) the browser changed natively,
    /// rendered again whatever the transaction does to them. `structural`:
    /// the browser added or removed nodes of the editor element itself.
    fn dispatch_with(&self, tr: Transaction, force: Vec<usize>, structural: bool) {
        struct Out {
            base: Option<String>,
            applied: Applied,
            jobs: Vec<LineJob>,
            active: Vec<Range<usize>>,
            caret_redrawn: bool,
        }
        // What the browser changed must be rendered again even where the text
        // is the same: the DOM there is the browser's, not ours [W-L2].
        {
            let mut view = self.view.borrow_mut();
            for &l in &force {
                if let Some(lv) = view.lines.get_mut(l) {
                    lv.hash = 0;
                }
            }
        }
        let out = self.model(move |st| {
            if tr.is_local() && st.readonly && !tr.changes.is_empty() {
                return None;
            }
            let base = (tr.report == Report::Changes && !tr.changes.is_empty())
                .then(|| st.text().to_string());
            // Where the forced lines start, in the new text.
            let forced: Vec<usize> = force
                .into_iter()
                .filter(|&l| l < st.doc().line_count())
                .map(|l| tr.changes.map_pos(st.doc().line_start(l), Assoc::Before))
                .collect();
            let applied = st.apply(tr);
            let doc = st.doc();
            let mut redraw = applied.redraw.clone();
            redraw.extend(forced.into_iter().map(|at| {
                let l = doc.line_of(at);
                l..l + 1
            }));
            let redraw = crate::decorations::merge_ranges(redraw);
            let s = applied.selection;
            let sel_lines = doc.line_of(s.from())..doc.line_of(s.to()) + 1;
            let caret_redrawn = redraw
                .iter()
                .any(|r| r.start < sel_lines.end && sel_lines.start < r.end);
            let jobs = redraw
                .iter()
                .flat_map(|r| r.clone())
                .filter(|&i| i < doc.line_count())
                .map(|i| LineJob {
                    idx: i,
                    text: doc.line(i).to_string(),
                    block: st.block(i).clone(),
                    preview: st.preview(i),
                })
                .collect();
            Some(Out {
                base,
                applied,
                jobs,
                active: active_lines(st),
                caret_redrawn,
            })
        });
        let Some(Out {
            base,
            applied,
            jobs,
            active,
            caret_redrawn,
        }) = out
        else {
            return;
        };
        // The host.
        let accepted = match (&applied.report, base) {
            (Report::Changes, Some(base)) => {
                if applied.boundary.before {
                    self.host.boundary();
                }
                let ok = self.host.edit(&base, &applied.changes.to_edits());
                if applied.boundary.after {
                    self.host.boundary();
                }
                ok
            }
            (Report::Rebased { base, changes }, _) => {
                changes.is_empty() || self.host.edit(base, &changes.to_edits())
            }
            _ => true,
        };
        // The DOM.
        let focused = self.has_focus();
        let active = if !focused {
            vec![]
        } else if self.mouse_down.get() {
            self.view.borrow().active_lines.clone()
        } else {
            active
        };
        let rendered = self.render_jobs(jobs);
        self.patch(&applied.splices, rendered, &active);
        if structural {
            self.repair_structure();
        }
        if !accepted {
            self.resync(applied.selection);
            return;
        }
        let remote = applied.origin == Origin::Remote;
        // A remote edit leaves the DOM selection alone unless the caret's line
        // was rendered again (and never scrolls: the page must not move under
        // the reader); everything else shows the new selection.
        if focused && (!remote || caret_redrawn) {
            self.place_dom_selection(applied.selection, applied.scroll);
        }
        self.sync_active();
        // (Also when the last mark just went: its highlight is still drawn.)
        if !self.model(|st| st.cursors().is_empty() && st.marks().is_empty())
            || self.marks.child_element_count() > 0
        {
            self.request_frame(false, true);
        }
        if remote {
            // Its `@` may have moved.
            if self.menu.borrow().is_some() {
                self.update_menu();
            }
        } else {
            self.update_menu();
        }
        if !remote && applied.origin != Origin::History {
            let (a, h) = applied.selection.pair();
            self.host.selection_changed(a, h);
        }
    }

    /// Replace our text with the host's, after it refused local edits.
    /// `caret` (in our current text) is mapped through the change.
    fn resync(&self, caret: Selection) {
        let Some(t) = self.host.text() else { return };
        self.ime.borrow_mut().pending = None;
        let tr = self.model(move |st| {
            let c = ChangeSet::diff(st.text(), &t);
            let sel = caret.map(&c, Assoc::After);
            Transaction::new(c, Origin::Remote).with_selection(sel)
        });
        let sel = tr.selection.unwrap_or_default();
        self.dispatch(tr);
        if self.has_focus() {
            self.place_dom_selection(sel, true);
        }
        self.host.selection_changed(sel.anchor, sel.head);
    }

    fn set_text_now(&self, new_text: String, caret_to_change: bool) {
        if self.ime.borrow().phase != Phase::Idle {
            // Remote text waits for the end of a composition.
            self.ime.borrow_mut().pending = Some(new_text);
            return;
        }
        // Native edits not handled yet are merged with the new text.
        if self.has_damage() {
            self.flush_native(Some(new_text));
            return;
        }
        let dom_sel = if self.has_focus() {
            self.read_selection()
        } else {
            None
        };
        let tr = self.model(move |st| {
            if let Some((a, h)) = dom_sel {
                st.set_selection(Selection::new(a, h));
            }
            let c = ChangeSet::diff(st.text(), &new_text);
            if c.is_empty() {
                return None;
            }
            if caret_to_change {
                let end = c
                    .replacements()
                    .last()
                    .map(|r| c.map_pos(r.to, Assoc::After))
                    .unwrap_or(0);
                Some(
                    Transaction::new(c, Origin::History)
                        .with_selection(Selection::cursor(end))
                        .scrolling(),
                )
            } else {
                Some(Transaction::new(c, Origin::Remote))
            }
        });
        if let Some(tr) = tr {
            self.dispatch(tr);
        }
    }

    /// Before acting on the user's behalf: finish an ending composition and
    /// take in native edits.
    fn settle(&self) {
        let phase = self.ime.borrow().phase;
        if phase != Phase::Idle {
            self.finish_composition();
        } else if self.has_damage() {
            self.flush_native(None);
        }
    }

    fn command_now(&self, cmd: Command) {
        if self.model(|st| st.readonly) {
            return;
        }
        self.settle();
        match cmd {
            Command::Undo => self.undo(),
            Command::Redo => self.redo(),
            c => {
                if let Some(tr) = self.model(move |st| commands::command(st, c)) {
                    self.dispatch(tr);
                }
            }
        }
        let _ = self.root.focus();
    }

    fn undo(&self) {
        if let Some(t) = self.host.undo() {
            self.set_text_now(t, true);
        }
    }

    fn redo(&self) {
        if let Some(t) = self.host.redo() {
            self.set_text_now(t, true);
        }
    }

    // ------------------------------------------------------------ selection

    fn dom_to_offset(&self, node: &Node, offset: u32) -> Option<usize> {
        let root: &Node = self.root.unchecked_ref();
        let (line, child) = if node.is_same_node(Some(root)) {
            match self.root.child_nodes().item(offset) {
                Some(c) => (self.line_index(&c)?, None),
                None => return Some(self.model(|st| st.text().len())),
            }
        } else {
            let c = dom::root_child(root, node)?;
            (self.line_index(&c)?, Some(c))
        };
        let (start, text) =
            self.model(move |st| (st.doc().line_start(line), st.doc().line(line).to_string()));
        Some(match child {
            None => start,
            Some(c) => start + dom::offset_in_line(c.unchecked_ref(), &text, node, offset),
        })
    }

    fn read_selection(&self) -> Option<(usize, usize)> {
        let sel = document().get_selection().ok()??;
        let an = sel.anchor_node()?;
        let fo = sel.focus_node()?;
        if !self.root.contains(Some(&an)) || !self.root.contains(Some(&fo)) {
            return None;
        }
        let a = self.dom_to_offset(&an, sel.anchor_offset())?;
        let h = self.dom_to_offset(&fo, sel.focus_offset())?;
        Some((a, h))
    }

    /// Show `sel` as the DOM selection.
    fn place_dom_selection(&self, sel: Selection, scroll: bool) {
        let ends = self.model(move |st| {
            let d = st.doc();
            let end = |p: usize| {
                let l = d.line_of(p);
                (l, d.line(l).to_string(), p - d.line_start(l))
            };
            (end(sel.anchor), end(sel.head))
        });
        let (an, hn) = {
            let view = self.view.borrow();
            let pos = |(l, text, off): &(usize, String, usize)| {
                view.lines
                    .get(*l)
                    .map(|lv| dom::offset_to_dom(&lv.el, text, *off))
            };
            (pos(&ends.0), pos(&ends.1))
        };
        if let (Some((an, ao)), Some((hn, ho))) = (an, hn)
            && let Ok(Some(s)) = document().get_selection()
        {
            let _ = s.set_base_and_extent(&an, ao, &hn, ho);
        }
        if scroll {
            self.request_frame(true, false);
        }
    }

    /// Mark the lines of the selection `active` (their syntax shows) while
    /// the editor has the focus, and the fences of a code block it is in.
    /// Not while the mouse button is down ([`Editor::mouse_released`]).
    fn sync_active(&self) {
        self.sync_cur();
        if self.mouse_down.get() {
            return;
        }
        // Markers shown or hidden on these lines move the highlights, and
        // vim's cursor is drawn where the selection is.
        if self.model(|st| !st.marks().is_empty() || st.vim.is_some()) {
            self.request_frame(false, true);
        }
        let lines = self.model(|st| active_lines(st));
        let want = if self.has_focus() { lines } else { vec![] };
        let mut view = self.view.borrow_mut();
        let n = view.lines.len();
        let want: Vec<Range<usize>> = want
            .into_iter()
            .map(|r| r.start.min(n)..r.end.min(n))
            .collect();
        let new: Vec<HtmlElement> = want
            .iter()
            .flat_map(|r| view.lines[r.clone()].iter().map(|l| l.el.clone()))
            .collect();
        let small = view.active.len() * new.len() <= 4096;
        for el in &view.active {
            if !(small && new.iter().any(|n| n.is_same_node(Some(el)))) {
                let _ = el.class_list().remove_1("active");
            }
        }
        for el in &new {
            let _ = el.class_list().add_1("active");
        }
        view.active = new;
        view.active_lines = want;
    }

    /// Give the caret's line the `cur` class and its number to the CSS
    /// (`--ln-cur` on the editor), for relative line numbers: one class
    /// and one property change as the caret moves, nothing re-rendered.
    fn sync_cur(&self) {
        let line = self.model(|st| st.doc().line_of(st.selection().head));
        let mut view = self.view.borrow_mut();
        let Some(el) = view.lines.get(line).map(|l| l.el.clone()) else {
            return;
        };
        if let Some((i, old)) = &view.cur {
            let same = old.is_same_node(Some(&el));
            // (A line drawn again in place has its classes set anew.)
            if same && *i == line && el.class_list().contains("cur") {
                return;
            }
            if !same {
                let _ = old.class_list().remove_1("cur");
            }
        }
        let _ = el.class_list().add_1("cur");
        let _ = self
            .root
            .style()
            .set_property("--ln-cur", &(line + 1).to_string());
        view.cur = Some((line, el));
    }

    /// The mouse button is up again: the lines of the selection show their
    /// Markdown now.
    fn mouse_released(&self) {
        if self.mouse_down.replace(false) && !self.run_now(|ed| ed.sync_active()) {
            self.defer(DEFER_ACTIVE);
        }
    }

    fn selection_from_dom(&self) {
        if self.ime.borrow().phase != Phase::Idle {
            return;
        }
        let Some((a, h)) = self.read_selection() else {
            self.sync_active();
            return;
        };
        let (changed, all) = self.model(move |st| {
            let c = st.selection().pair() != (a, h);
            st.set_selection(Selection::new(a, h));
            (c, a.min(h) == 0 && a.max(h) == st.doc().len())
        });
        self.sync_active();
        if changed {
            // Selecting all doesn't go to the end.
            if self.mouse_down.get() || all {
                self.follow_caret_sideways();
            } else {
                // Moved by keys (the browser's own moves): the browser
                // scrolls, but not clear of what covers the top.
                self.request_frame(true, false);
            }
            self.update_menu();
            self.host.selection_changed(a, h);
        }
    }

    // ------------------------------------------------------------ teardown

    /// Stop everything that could call back into the editor [W-L5]:
    /// listeners, the mutation observer, the frame and composition timers.
    fn teardown(&self) {
        if self.destroyed.replace(true) {
            return;
        }
        if self.col_drag.borrow_mut().take().is_some() {
            resizing(false);
        }
        for (t, name, capture, cb) in self.listeners.borrow_mut().drain(..) {
            let _ = t.remove_event_listener_with_callback_and_bool(
                name,
                cb.as_ref().unchecked_ref(),
                capture,
            );
        }
        if let Some((o, _cb)) = self.observer.borrow_mut().take() {
            o.disconnect();
        }
        if let Some((o, _cb)) = self.resize.borrow_mut().take() {
            o.disconnect();
        }
        if let Some(w) = web_sys::window() {
            if let Some(id) = self.frame.take() {
                let _ = w.cancel_animation_frame(id);
            }
            if let Some(id) = self.ime_timer.take() {
                w.clear_timeout_with_handle(id);
            }
        }
        self.frame_cb.borrow_mut().take();
        self.ime_cb.borrow_mut().take();
        self.records.borrow_mut().clear();
    }

    /// Whether the editor was destroyed (for tests).
    pub fn is_destroyed(&self) -> bool {
        self.destroyed.get()
    }
}

/// The lines whose syntax shows while the editor has the focus: the
/// selection's, and the fences of the code blocks it starts or ends in (so
/// that the options of a block can be seen and edited from inside it).
fn active_lines(st: &EditorState) -> Vec<Range<usize>> {
    let doc = st.doc();
    let s = st.selection();
    let (a, b) = (doc.line_of(s.from()), doc.line_of(s.to()));
    let mut out = Vec::with_capacity(3);
    out.push(a..b + 1);
    for line in [a, b] {
        if let Some((open, close)) = st.code_block(line) {
            out.push(open..open + 1);
            out.extend(close.map(|c| c..c + 1));
        }
        // An HTML block shows its source, without the preview, while the
        // selection is in it; a block of display math its source, the
        // formula still under it.
        out.extend(st.preview_block(line));
    }
    crate::decorations::merge_ranges(out)
}

/// The part of a line of code that scrolls sideways (`.lx`; blank lines
/// have none).
fn code_part(line: &HtmlElement) -> Option<Element> {
    line.first_element_child()
        .filter(|e| e.class_list().contains("lx"))
}

/// Scroll a line of code sideways to `x`: its scrolling part, or the guides
/// of a blank line (which has none).
fn set_code_scroll(line: &HtmlElement, x: i32) {
    match code_part(line) {
        Some(lx) => {
            if lx.scroll_left() != x {
                lx.set_scroll_left(x);
            }
        }
        _ => {
            let guides = line
                .query_selector(":scope > .igs")
                .ok()
                .flatten()
                .and_then(|g| g.dyn_into::<HtmlElement>().ok());
            if let Some(g) = guides {
                let s = g.style();
                let _ = if x == 0 {
                    s.remove_property("transform").map(|_| ())
                } else {
                    s.set_property("transform", &format!("translateX({}px)", -x))
                };
            }
        }
    }
}

/// Show on a copy button that it copied (its icon turns into a check).
pub fn flash_copied(button: &Element) {
    let _ = button.class_list().add_1("copied");
    let b = button.clone();
    let done = Closure::once_into_js(move || {
        let _ = b.class_list().remove_1("copied");
    });
    if let Some(w) = web_sys::window() {
        let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(done.unchecked_ref(), 1500);
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.teardown();
    }
}
