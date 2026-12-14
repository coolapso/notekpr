//! Editing a drawing, as Excalidraw does (`App.tsx` and its actions; MIT,
//! see `PORTED.md`): tools, the style new elements get, selecting, making,
//! moving, resizing, turning, erasing, and the everyday commands.
//!
//! Pure: the app feeds pointer events (in drawing coordinates) and
//! commands; each answers with the elements that changed ([`Output`]),
//! which the app writes to the drawing's CRDT — while a gesture goes on as
//! a preview, at its end for good.

pub mod binding;
mod commands;
pub mod crop;
pub mod elbow;
pub mod frame;
mod gesture;
pub mod hit;
pub mod label;
mod library;
pub mod new;
pub mod points;
pub mod snap;
pub mod transform;

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::geom::{self, Point};
use crate::order;
use crate::scene::{Element, ElementType, Scene, num};
use transform::{Frame, Handle};

/// What new elements are made with: Excalidraw's `currentItem…`.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub stroke_color: String,
    pub background_color: String,
    pub fill_style: String,
    pub stroke_width: f64,
    pub stroke_style: String,
    /// Sloppiness: 0, 1 or 2.
    pub roughness: f64,
    pub opacity: f64,
    /// Rounded edges (rectangles, diamonds, lines).
    pub round_edges: bool,
    pub font_family: u32,
    pub font_size: f64,
    pub text_align: String,
    pub start_arrowhead: Option<String>,
    pub end_arrowhead: Option<String>,
    /// `sharp`, `round` (curved) or `elbow`.
    pub arrow_type: String,
    /// Pen strokes: `variable` (with pressure) or `constant`.
    pub stroke_variability: String,
    /// Sticky notes' own colours: their ink and their paper.
    pub sticky_stroke_color: String,
    pub sticky_background_color: String,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            stroke_color: crate::color::palette::BLACK.into(),
            background_color: "transparent".into(),
            fill_style: "solid".into(),
            stroke_width: 2.0,
            stroke_style: "solid".into(),
            roughness: 1.0,
            opacity: 100.0,
            round_edges: true,
            font_family: crate::fonts::DEFAULT,
            font_size: 20.0,
            text_align: "left".into(),
            start_arrowhead: None,
            end_arrowhead: Some("arrow".into()),
            arrow_type: "round".into(),
            stroke_variability: "variable".into(),
            sticky_stroke_color: crate::sticky::INK.into(),
            sticky_background_color: crate::sticky::BACKGROUND.into(),
        }
    }
}

/// The tools of the toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Selection,
    Hand,
    Rectangle,
    Diamond,
    Ellipse,
    Arrow,
    Line,
    Freedraw,
    Text,
    StickyNote,
    Image,
    Eraser,
    Frame,
    Laser,
}

impl Tool {
    /// The keyboard shortcuts Excalidraw has for them.
    pub fn from_key(key: &str) -> Option<Tool> {
        Some(match key.to_lowercase().as_str() {
            "v" | "1" => Tool::Selection,
            "h" => Tool::Hand,
            "r" | "2" => Tool::Rectangle,
            "d" | "3" => Tool::Diamond,
            "o" | "4" => Tool::Ellipse,
            "a" | "5" => Tool::Arrow,
            "l" | "6" => Tool::Line,
            "p" | "7" => Tool::Freedraw,
            "t" | "8" => Tool::Text,
            "n" => Tool::StickyNote,
            "9" => Tool::Image,
            "e" | "0" => Tool::Eraser,
            "f" => Tool::Frame,
            "k" => Tool::Laser,
            _ => return None,
        })
    }

    fn shape(self) -> Option<ElementType> {
        Some(match self {
            Tool::Rectangle => ElementType::Rectangle,
            Tool::Diamond => ElementType::Diamond,
            Tool::Ellipse => ElementType::Ellipse,
            Tool::Frame => ElementType::Frame,
            Tool::StickyNote => ElementType::StickyNote,
            _ => return None,
        })
    }
}

/// Where new ids, seeds and the time come from (the app's randomness).
pub trait Random {
    /// An id like Excalidraw's (21 characters).
    fn id(&mut self) -> String;
    /// A random 31-bit number.
    fn seed(&mut self) -> i32;
    /// Milliseconds since 1970.
    fn now(&self) -> f64;
}

/// Keys held during a pointer event.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    /// Ctrl or ⌘.
    pub ctrl: bool,
}

/// What an event changed.
#[derive(Debug, Default)]
pub struct Output {
    /// Elements to write, whole (new ones too).
    pub changed: Vec<Element>,
    /// The gesture is over: write them for good (one undo step).
    pub done: bool,
    /// Open text editing for this text element.
    pub edit_text: Option<String>,
    /// The tool went back to the selection tool.
    pub tool_changed: bool,
}

/// The line or arrow whose points are edited one by one (Excalidraw's
/// line editor), and its selected points.
#[derive(Clone, Debug, PartialEq)]
pub struct LineEditor {
    pub id: String,
    pub selected: Vec<usize>,
}

/// The shape an arrow's dragged end will attach to (shown highlighted):
/// since when (ms) the end is over it, and whether it attaches `inside`
/// (held there long enough).
#[derive(Clone, Debug, PartialEq)]
pub struct BindHover {
    pub id: String,
    pub since: f64,
    pub inside: bool,
}

/// How long an arrow's end is held over a shape before it attaches inside
/// it, at the point (`BIND_MODE_TIMEOUT`, ms).
pub const BIND_INSIDE_AFTER: f64 = 700.0;

/// The handles of the selected line or arrow, for drawing them.
#[derive(Clone, Debug, PartialEq)]
pub struct PointHandles {
    pub points: Vec<Point>,
    pub selected: Vec<usize>,
    pub midpoints: Vec<Point>,
    /// Every point is being edited (bigger handles).
    pub editing: bool,
    /// Only the ends are handles (elbow arrows).
    pub ends_only: bool,
}

/// A drag in progress.
#[derive(Clone, Debug)]
enum Gesture {
    /// Drawing a new box-like element from `origin`.
    Creating {
        id: String,
        origin: Point,
    },
    /// A new line or arrow whose last point follows the pointer; `dragged`
    /// once it was (then it ends with the pointer's release).
    Linear {
        id: String,
        points: Vec<Point>,
        dragged: bool,
        /// The button is still down since it began (else moving the
        /// pointer only shows where the next click goes).
        pressed: bool,
    },
    /// A pen stroke.
    Pen {
        id: String,
        points: Vec<Point>,
        pressures: Vec<f64>,
    },
    Moving {
        start: Point,
        originals: Vec<Element>,
        moved: bool,
        /// Alt was held: copies are made and moved (Excalidraw's
        /// Alt+drag), once it really moves.
        copy: bool,
    },
    /// Points of a line or arrow dragged (`indices`; the one grabbed,
    /// `grabbed`) from where they were in `original`; `insert`: a point
    /// added there first (a handle halfway along a segment was grabbed);
    /// `keep`: the points selected stay so after a click (Shift).
    Points {
        original: Element,
        indices: Vec<usize>,
        grabbed: usize,
        offset: Point,
        origin: Point,
        moved: bool,
        insert: Option<(usize, Point)>,
        keep: bool,
    },
    /// A picture being cropped: a handle dragged (`crop::crop`).
    Crop {
        original: Element,
        handle: Handle,
    },
    /// A picture being cropped: moved within its crop.
    CropPan {
        original: Element,
        start: Point,
    },
    /// An arrow's label dragged along it.
    Label {
        id: String,
        arrow: Element,
        offset: Point,
        moved: bool,
    },
    Resizing {
        handle: Handle,
        frame: Frame,
        originals: Vec<Element>,
        offset: Point,
    },
    Rotating {
        start: Point,
        frame: Frame,
        originals: Vec<Element>,
    },
    BoxSelecting {
        start: Point,
        current: Point,
        before: Vec<String>,
    },
    Erasing {
        ids: BTreeSet<String>,
    },
    /// Moving a segment of an elbow arrow (it stays where it is put).
    Segment {
        id: String,
        index: usize,
    },
}

/// The editor's state for one open drawing.
#[derive(Clone, Debug)]
pub struct Editor {
    pub tool: Tool,
    /// The tool stays after drawing something (Excalidraw's lock).
    pub tool_locked: bool,
    pub style: Style,
    /// Selected elements, in the order selected.
    pub selection: Vec<String>,
    gesture: Option<Gesture>,
    /// The text being edited.
    pub editing_text: Option<String>,
    /// Measures a line of text in a CSS font (the app's, with the browser).
    pub measure: fn(&str, &str) -> f64,
    /// The zoom of the last pointer event (how near counts).
    zoom: f64,
    /// Editing the points of a line or arrow.
    pub line_editor: Option<LineEditor>,
    /// The picture being cropped, and its own size in pixels.
    pub cropping: Option<(String, (f64, f64))>,
    /// Where an arrow's dragged end will attach.
    pub bind_hover: Option<BindHover>,
    /// Snapping to the grid and to other elements, and what snaps.
    pub snap: snap::Snapping,
    /// The frame where what is drawn or dragged goes (shown).
    frame_to_highlight: Option<String>,
}

/// A guess at a line's width without a browser: about half the font size a
/// character.
pub fn guess_width(font: &str, line: &str) -> f64 {
    let size: f64 = font
        .split("px")
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(20.0);
    line.chars().count() as f64 * size * 0.55
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            tool: Tool::Selection,
            tool_locked: false,
            style: Style::default(),
            selection: Vec::new(),
            gesture: None,
            editing_text: None,
            measure: guess_width,
            zoom: 1.0,
            line_editor: None,
            cropping: None,
            bind_hover: None,
            snap: snap::Snapping::default(),
            frame_to_highlight: None,
        }
    }
}

/// Marks an element as changed (`bumpVersion`): a new version and nonce.
pub fn bump(e: &mut Element, rng: &mut dyn Random) {
    e.set("version", num(e.version() as f64 + 1.0));
    e.set("versionNonce", json!(rng.seed()));
    e.set("updated", num(rng.now()));
}

/// Arrows attached to what `out` changed follow it (they are added).
fn arrows_follow(scene: &Scene, out: &mut Output, rng: &mut dyn Random) {
    let n = out.changed.len();
    binding::update_arrows(scene, &mut out.changed);
    for e in &mut out.changed[n..] {
        bump(e, rng);
    }
}

/// A stacking index above every element.
fn top_index(scene: &Scene) -> Option<String> {
    let last = scene.elements.iter().filter_map(Element::index).max();
    order::key_between(last, None)
}

/// The outermost group an element is in.
fn outer_group(e: &Element) -> Option<&str> {
    e.group_ids().last().copied()
}

impl Editor {
    pub fn is_selected(&self, id: &str) -> bool {
        self.selection.iter().any(|s| s == id)
    }

    /// The selected elements that are there, in stacking order.
    pub fn selected<'a>(&self, scene: &'a Scene) -> Vec<&'a Element> {
        scene
            .visible()
            .filter(|e| self.is_selected(e.id()))
            .collect()
    }

    /// Whether a drag is going on.
    pub fn busy(&self) -> bool {
        self.gesture.is_some()
    }

    /// The box being drawn to select, if one is.
    pub fn selection_box(&self) -> Option<[f64; 4]> {
        match &self.gesture {
            Some(Gesture::BoxSelecting { start, current, .. }) => {
                Some([start[0], start[1], current[0], current[1]])
            }
            _ => None,
        }
    }

    /// The elements an eraser drag will delete.
    pub fn erasing(&self) -> Vec<String> {
        match &self.gesture {
            Some(Gesture::Erasing { ids }) => ids.iter().cloned().collect(),
            _ => Vec::new(),
        }
    }

    pub fn set_tool(&mut self, tool: Tool) {
        self.tool = tool;
        self.gesture = None;
        self.line_editor = None;
        self.cropping = None;
        self.snap.clear();
        self.frame_to_highlight = None;
        if tool != Tool::Selection {
            self.selection.clear();
        }
    }

    /// Selects `e` and the rest of its outermost group.
    fn select_with_group(&mut self, scene: &Scene, e: &Element, add: bool) {
        if !add {
            self.selection.clear();
        }
        let ids: Vec<String> = match outer_group(e) {
            Some(g) => scene
                .visible()
                .filter(|o| o.group_ids().contains(&g))
                .map(|o| o.id().to_string())
                .collect(),
            None => vec![e.id().to_string()],
        };
        for id in ids {
            if !self.is_selected(&id) {
                self.selection.push(id);
            }
        }
    }

    /// The selected elements with their labels (they go along).
    fn moving_set(&self, scene: &Scene) -> Vec<Element> {
        let mut ids: BTreeSet<String> = self.selection.iter().cloned().collect();
        for e in self.selected(scene) {
            for b in e.bound_elements() {
                if b.kind == "text" {
                    ids.insert(b.id);
                }
            }
        }
        scene
            .visible()
            .filter(|e| ids.contains(e.id()) && !e.is_locked())
            .cloned()
            .collect()
    }

    /// The selection's frame, unless it is locked. A line or arrow of two
    /// points (or an elbow arrow, or one whose points are edited) has none
    /// of its own: its points are its handles (`hasBoundingBox`).
    pub fn frame(&self, scene: &Scene) -> Option<Frame> {
        let selected = self.selected(scene);
        if selected.iter().any(|e| e.is_locked()) {
            return None;
        }
        if let [e] = selected.as_slice()
            && points::is_linear(e)
            && (e.points().len() <= 2 || points::is_elbow(e) || self.editing_line(e.id()))
        {
            return None;
        }
        transform::frame(&selected)
    }

    /// The selected line or arrow, when it is selected alone and not
    /// locked.
    pub fn single_linear<'a>(&self, scene: &'a Scene) -> Option<&'a Element> {
        match self.selected(scene).as_slice() {
            [e] if points::is_linear(e) && !e.is_locked() => Some(*e),
            _ => None,
        }
    }

    /// Whether the points of `id` are being edited.
    pub fn editing_line(&self, id: &str) -> bool {
        self.line_editor.as_ref().is_some_and(|l| l.id == id)
    }

    /// The selected line's or arrow's handles, for drawing them.
    pub fn point_handles(&self, scene: &Scene, zoom: f64) -> Option<PointHandles> {
        let line = self.single_linear(scene)?;
        if matches!(
            self.gesture,
            Some(Gesture::Moving { .. } | Gesture::Resizing { .. } | Gesture::Rotating { .. })
        ) {
            return None;
        }
        let editing = self.editing_line(line.id());
        let labelled = label_of(scene, line).is_some();
        Some(PointHandles {
            points: points::global(line),
            selected: self
                .line_editor
                .as_ref()
                .filter(|_| editing)
                .map(|l| l.selected.clone())
                .unwrap_or_default(),
            midpoints: points::midpoints(line, editing, labelled, zoom)
                .into_iter()
                .flatten()
                .collect(),
            editing,
            ends_only: points::is_elbow(line),
        })
    }

    /// A press on the selected line's or arrow's handles or label: the drag
    /// it starts (`LinearElementEditor.handlePointerDown`).
    fn line_pointer_down(
        &mut self,
        scene: &Scene,
        line: &Element,
        p: Point,
        mods: Mods,
        zoom: f64,
    ) -> Option<Gesture> {
        let editing = self.editing_line(line.id());
        let reach = (points::HANDLE + 1.0) / zoom;
        let point = points::point_at(line, p, zoom);
        if point.is_none() {
            // Halfway along a segment: a new point there, once dragged.
            let labelled = label_of(scene, line).is_some();
            let mid = points::midpoints(line, editing, labelled, zoom)
                .into_iter()
                .enumerate()
                .find_map(|(i, m)| m.filter(|m| geom::distance(*m, p) <= reach).map(|m| (i, m)));
            if let Some((i, m)) = mid {
                return Some(Gesture::Points {
                    original: line.clone(),
                    indices: vec![i + 1],
                    grabbed: i + 1,
                    offset: [p[0] - m[0], p[1] - m[1]],
                    origin: p,
                    moved: false,
                    insert: Some((i + 1, points::local(line, m))),
                    keep: false,
                });
            }
            // An arrow's (or line's) label slides along it.
            if let Some(t) = label_of(scene, line).filter(|_| label::on_path(line))
                && p[0] >= t.x()
                && p[0] <= t.x() + t.width()
                && p[1] >= t.y()
                && p[1] <= t.y() + t.height()
            {
                return Some(Gesture::Label {
                    id: t.id().to_string(),
                    arrow: line.clone(),
                    offset: [
                        p[0] - (t.x() + t.width() / 2.0),
                        p[1] - (t.y() + t.height() / 2.0),
                    ],
                    moved: false,
                });
            }
        }
        let i = point?;
        let mut indices = vec![i];
        if let Some(le) = self.line_editor.as_mut().filter(|_| editing) {
            // Shift adds the point to those selected (or takes it away);
            // a selected point drags the others along.
            if mods.shift {
                if le.selected.contains(&i) {
                    le.selected.retain(|x| *x != i);
                    return None;
                }
                le.selected.push(i);
                le.selected.sort_unstable();
            } else if !le.selected.contains(&i) {
                le.selected = vec![i];
            }
            indices = le.selected.clone();
        }
        let g = points::global(line)[i];
        Some(Gesture::Points {
            original: line.clone(),
            indices,
            grabbed: i,
            offset: [p[0] - g[0], p[1] - g[1]],
            origin: p,
            moved: false,
            insert: None,
            keep: mods.shift,
        })
    }

    /// Puts `e` on top of everything, selected (a picture put in).
    pub fn add_on_top(&mut self, scene: &Scene, mut e: Element, rng: &mut dyn Random) -> Output {
        e.set("index", top_index(scene).map_or(Value::Null, Value::String));
        bump(&mut e, rng);
        self.selection = vec![e.id().to_string()];
        self.line_editor = None;
        let tool_changed = self.tool != Tool::Selection;
        self.tool = Tool::Selection;
        Output {
            changed: vec![e],
            done: true,
            tool_changed,
            ..Output::default()
        }
    }

    /// The selected picture, alone and not locked (Enter or a double click
    /// crops it: the app knows its size, `start_crop`).
    pub fn single_picture<'a>(&self, scene: &'a Scene) -> Option<&'a Element> {
        match self.selected(scene).as_slice() {
            [e] if e.kind() == ElementType::Image && !e.is_locked() => Some(*e),
            _ => None,
        }
    }

    /// Crops the selected picture, whose own size is `natural` (pixels),
    /// until Enter, Escape or a click elsewhere. Whether it does.
    pub fn start_crop(&mut self, scene: &Scene, natural: (f64, f64)) -> bool {
        let Some(e) = self.single_picture(scene) else {
            return false;
        };
        // A picture cropped before knows its size.
        let natural = crop::crop_of(e).map_or(natural, |c| (c.natural_width, c.natural_height));
        self.cropping = Some((e.id().to_string(), natural));
        self.line_editor = None;
        true
    }

    /// Starts or ends editing the points of the selected line or arrow one
    /// by one (Excalidraw's line editor; not elbow arrows). Whether it did.
    pub fn toggle_line_editor(&mut self, scene: &Scene) -> bool {
        if self.line_editor.take().is_some() {
            return true;
        }
        match self.single_linear(scene) {
            Some(e) if !points::is_elbow(e) => {
                self.line_editor = Some(LineEditor {
                    id: e.id().to_string(),
                    selected: Vec::new(),
                });
                true
            }
            _ => false,
        }
    }

    /// The shape an arrow's dragged end will attach to, and whether inside
    /// it (for the highlight).
    pub fn binding_target(&self) -> Option<&BindHover> {
        self.bind_hover.as_ref().filter(|_| self.gesture.is_some())
    }
}

/// The label of a shape or arrow, if it has one.
fn label_of<'a>(scene: &'a Scene, e: &Element) -> Option<&'a Element> {
    e.bound_elements()
        .iter()
        .filter(|b| b.kind == "text")
        .find_map(|b| scene.element(&b.id))
        .filter(|t| !t.is_deleted())
}

/// An arrow whose dragged ends (`ends`: the start, the end) attach to what
/// they are over, landing on its outline (`inside` once held there
/// [`BIND_INSIDE_AFTER`]); returns it, the shapes that gain or lose it, and
/// what its end is over now.
fn bind_dragged_ends(
    scene: &Scene,
    original: &Element,
    moved: &Element,
    ends: [bool; 2],
    zoom: f64,
    now: f64,
    hover: Option<BindHover>,
) -> (Element, Vec<Element>, Option<BindHover>) {
    let mut a = moved.clone();
    let mut shapes: Vec<Element> = Vec::new();
    let mut over = None;
    for (start, dragged) in [(true, ends[0]), (false, ends[1])] {
        if !dragged {
            continue;
        }
        let g = points::global(&a);
        let end = if start { g[0] } else { g[g.len() - 1] };
        let target = binding::target_at(scene, end, zoom, a.id()).map(|t| t.id().to_string());
        let same = hover.as_ref().filter(|h| Some(&h.id) == target.as_ref());
        let since = same.map_or(now, |h| h.since);
        let inside = target.is_some() && now - since >= BIND_INSIDE_AFTER;
        over = target.map(|id| BindHover { id, since, inside });
        let (b, shape) = binding::attach_as(&a, start, end, scene, zoom, inside);
        a = b;
        if let Some(sh) = shape {
            match shapes.iter_mut().find(|s| s.id() == sh.id()) {
                Some(slot) => *slot = sh,
                None => shapes.push(sh),
            }
        }
    }
    // The ends land on the shapes' outlines (the other end too re-aims).
    a = binding::follow(&a, scene, &shapes);
    for r in binding::released(scene, original, &a) {
        if !shapes.iter().any(|s| s.id() == r.id()) {
            shapes.push(r);
        }
    }
    (a, shapes, over)
}

/// [`Editor::relayout`], measuring with `measure`.
fn relayout_labels(measure: fn(&str, &str) -> f64, scene: &Scene, changed: &mut Vec<Element>) {
    let containers: Vec<Element> = changed
        .iter()
        .filter(|e| label::can_hold(e))
        .cloned()
        .collect();
    for c in containers {
        for b in c.bound_elements().iter().filter(|b| b.kind == "text") {
            let current = changed
                .iter()
                .find(|e| e.id() == b.id)
                .cloned()
                .or_else(|| scene.element(&b.id).cloned());
            let Some(t) = current.filter(|t| !t.is_deleted()) else {
                continue;
            };
            let (t, _) = label::layout(&c, &t, &measure);
            match changed.iter_mut().find(|e| e.id() == t.id()) {
                Some(slot) => *slot = t,
                None => changed.push(t),
            }
        }
    }
    let labels: Vec<Element> = changed
        .iter()
        .filter(|e| e.kind() == ElementType::Text && e.container_id().is_some())
        .cloned()
        .collect();
    for t in labels {
        let Some(c) = t.container_id().and_then(|c| {
            changed
                .iter()
                .find(|e| e.id() == c)
                .cloned()
                .or_else(|| scene.element(c).cloned())
        }) else {
            continue;
        };
        let (t, grown) = label::layout(&c, &t, &measure);
        if let Some(slot) = changed.iter_mut().find(|e| e.id() == t.id()) {
            *slot = t;
        }
        if let Some(g) = grown {
            match changed.iter_mut().find(|e| e.id() == g.id()) {
                Some(slot) => *slot = g,
                None => changed.push(g),
            }
        }
    }
}

#[cfg(test)]
mod tests;
