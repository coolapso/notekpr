use std::collections::{BTreeSet, HashMap};

use serde_json::{Value, json};

use super::{
    Editor, Gesture, Mods, Output, Random, Tool, arrows_follow, binding, bump, elbow, frame, hit,
    label, new, outer_group, points, relayout_labels, snap,
};
use crate::bounds;
use crate::geom::Point;
use crate::order;
use crate::scene::{Element, ElementType, Scene, num};

impl Editor {
    /// Escape: a line made point by point ends; else the selection clears.
    pub fn escape(&mut self, scene: &Scene, rng: &mut dyn Random) -> Output {
        if let Some(Gesture::Linear { id, mut points, .. }) = self.gesture.take() {
            points.pop();
            let mut out = Output::default();
            if let Some(mut e) = scene.element(&id).cloned() {
                new::normalize_points(&mut e, &points);
                out.changed.push(e);
            }
            // The element now has its points without the pointer's.
            let mut s2 = scene.clone();
            for c in &out.changed {
                if let Some(slot) = s2.elements.iter_mut().find(|x| x.id() == c.id()) {
                    *slot = c.clone();
                }
            }
            let mut fin = self.finish_linear(&s2, &id, rng);
            fin.changed.splice(0..0, out.changed);
            return fin;
        }
        self.gesture = None;
        self.bind_hover = None;
        self.snap.clear();
        self.frame_to_highlight = None;
        // Cropping or editing a line's points ends first; what was being
        // changed stays selected.
        if self.cropping.take().is_none() && self.line_editor.take().is_none() {
            self.selection.clear();
        }
        Output::default()
    }

    /// Ends text editing with `text` (measured with `measure`); an empty
    /// text is deleted.
    pub fn finish_text(
        &mut self,
        scene: &Scene,
        text: &str,
        measure: new::Measure,
        rng: &mut dyn Random,
    ) -> Output {
        let mut out = Output::default();
        let Some(id) = self.editing_text.take() else {
            return out;
        };
        let Some(e) = scene.element(&id) else {
            return out;
        };
        if frame::is_frame(e) {
            let mut f = frame::renamed(e, text);
            bump(&mut f, rng);
            out.changed.push(f);
            out.done = true;
            return out;
        }
        let mut e = e.clone();
        let text = text.replace("\r\n", "\n");
        let container = e
            .container_id()
            .and_then(|c| scene.element(c))
            .filter(|c| !c.is_deleted());
        if let Some(c) = container {
            if text.trim().is_empty() {
                // An empty label goes, and its container forgets it.
                e.set("isDeleted", json!(true));
                let mut c = c.clone();
                let kept: Vec<Value> = c
                    .bound_elements()
                    .iter()
                    .filter(|b| b.id != id)
                    .map(|b| json!({"id": b.id, "type": b.kind}))
                    .collect();
                c.set(
                    "boundElements",
                    if kept.is_empty() {
                        Value::Null
                    } else {
                        Value::Array(kept)
                    },
                );
                bump(&mut c, rng);
                out.changed.push(c);
            } else {
                e.set("originalText", json!(text));
                let (t, grown) = label::layout(c, &e, &self.measure);
                e = t;
                if let Some(mut g) = grown {
                    bump(&mut g, rng);
                    out.changed.push(g);
                }
            }
            bump(&mut e, rng);
            out.changed.push(e);
            out.done = true;
            return out;
        }
        let gone = text.trim().is_empty();
        if gone {
            e.set("isDeleted", json!(true));
            self.selection.retain(|s| *s != id);
        } else {
            let (w, h) = new::text_size(
                &text,
                e.font_size(),
                e.font_family(),
                e.line_height(),
                measure,
            );
            // Centred and right-aligned texts grow from their side.
            let dx = match e.text_align() {
                "center" => (e.width() - w) / 2.0,
                "right" => e.width() - w,
                _ => 0.0,
            };
            if e.width() > 0.0 {
                e.set("x", num(e.x() + dx));
            }
            e.set("text", json!(text));
            e.set("originalText", json!(text));
            e.set("width", num(w));
            e.set("height", num(h));
        }
        let mut changed = vec![e];
        if gone {
            // Arrows attached to the text let go of it.
            binding::update_arrows(scene, &mut changed);
        }
        for mut e in changed {
            bump(&mut e, rng);
            out.changed.push(e);
        }
        out.done = true;
        if !self.tool_locked && self.tool == Tool::Text {
            self.tool = Tool::Selection;
            out.tool_changed = true;
        }
        out
    }

    /// A double click: edits the points of the selected line (an arrow's
    /// with Ctrl), the text or label there (a shape's label is made if it
    /// has none), or starts a new text.
    pub fn double_click(
        &mut self,
        scene: &Scene,
        p: Point,
        mods: Mods,
        zoom: f64,
        rng: &mut dyn Random,
    ) -> Output {
        self.gesture = None;
        // On a segment's handle of the elbow arrow selected: a moved segment
        // lets go.
        if let [a] = self.selected(scene).as_slice()
            && a.is_elbowed()
            && let Some(i) = elbow::segment_at(a, p, zoom)
        {
            let mut out = Output::default();
            if elbow::is_fixed(a, i) && !a.is_locked() {
                let mut c = elbow::release_segment(a, scene, i);
                bump(&mut c, rng);
                out.changed.push(c);
                out.done = true;
            }
            return out;
        }
        // Ctrl edits a line's or arrow's points; without, they take a label.
        if let Some(line) = self.single_linear(scene)
            && mods.ctrl
            && !points::is_elbow(line)
            && (hit::hits(line, p, zoom) || points::point_at(line, p, zoom).is_some())
        {
            if !self.editing_line(line.id()) {
                self.toggle_line_editor(scene);
            }
            return Output::default();
        }
        match hit::element_at(scene, p, zoom, false) {
            Some(e) if e.kind() == ElementType::Text => self.edit_text(e.id()),
            Some(e) if label::can_hold(e) => {
                let id = e.id().to_string();
                self.edit_label(scene, &id, rng)
            }
            // On a frame's name: it is renamed.
            Some(e) if frame::is_frame(e) && frame::on_name(e, p, zoom, &self.measure, 0.0) => {
                self.edit_text(e.id())
            }
            Some(_) => Output::default(),
            None if hit::container_at(scene, p, zoom).is_some() => {
                let id = hit::container_at(scene, p, zoom)
                    .expect("checked")
                    .id()
                    .to_string();
                self.edit_label(scene, &id, rng)
            }
            None => {
                let tool = self.tool;
                self.tool = Tool::Text;
                let out = self.pointer_down(scene, p, None, Mods::default(), zoom, rng);
                self.tool = tool;
                out
            }
        }
    }

    /// Enter: edits the selected text, or the selected shape's label; the
    /// points of the selected line (an arrow's with Ctrl), or ends editing
    /// them.
    pub fn enter(&mut self, scene: &Scene, ctrl: bool, rng: &mut dyn Random) -> Output {
        if self.line_editor.take().is_some() || self.cropping.take().is_some() {
            return Output::default();
        }
        if let Some(line) = self.single_linear(scene)
            && (line.kind() == ElementType::Line || ctrl)
        {
            self.toggle_line_editor(scene);
            return Output::default();
        }
        let selected = self.selected(scene);
        match selected.as_slice() {
            [e] if e.kind() == ElementType::Text => {
                let id = e.id().to_string();
                self.edit_text(&id)
            }
            [e] if label::can_hold(e) => {
                let id = e.id().to_string();
                self.edit_label(scene, &id, rng)
            }
            [e] if frame::is_frame(e) => {
                let id = e.id().to_string();
                self.edit_text(&id)
            }
            _ => Output::default(),
        }
    }

    fn edit_text(&mut self, id: &str) -> Output {
        self.selection = vec![id.to_string()];
        self.editing_text = Some(id.to_string());
        Output {
            edit_text: Some(id.to_string()),
            ..Output::default()
        }
    }

    /// Edits a shape's or arrow's label, making it if there's none.
    pub fn edit_label(&mut self, scene: &Scene, container: &str, rng: &mut dyn Random) -> Output {
        let Some(c) = scene.element(container) else {
            return Output::default();
        };
        let existing = c
            .bound_elements()
            .iter()
            .filter(|b| b.kind == "text")
            .find_map(|b| scene.element(&b.id))
            .filter(|t| !t.is_deleted())
            .map(|t| t.id().to_string());
        if let Some(id) = existing {
            let out = self.edit_text(&id);
            self.selection = vec![c.id().to_string()];
            return out;
        }
        let (t, mut c2) = label::new_label(c, &self.style, rng);
        let (mut t, _) = label::layout(&c2, &t, &self.measure);
        // Just above its container in the stacking order.
        let next = scene
            .elements
            .iter()
            .filter_map(Element::index)
            .filter(|i| Some(*i) > c.index())
            .min();
        t.set(
            "index",
            order::key_between(c.index(), next).map_or(Value::Null, Value::String),
        );
        bump(&mut c2, rng);
        let id = t.id().to_string();
        self.selection = vec![c.id().to_string()];
        self.editing_text = Some(id.clone());
        Output {
            changed: vec![c2, t],
            done: false,
            edit_text: Some(id),
            tool_changed: false,
        }
    }

    /// Lays out again the labels of containers among `changed` (they
    /// changed size), and labels among them (their font changed).
    pub(super) fn relayout(&self, scene: &Scene, changed: &mut Vec<Element>) {
        relayout_labels(self.measure, scene, changed);
    }
    /// Deletes what is selected (with labels); while editing a line's
    /// points, the selected points (the line, if fewer than two are left).
    pub fn delete_selected(&mut self, scene: &Scene, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        if let Some(le) = self.line_editor.as_mut().filter(|l| !l.selected.is_empty())
            && let Some(line) = scene.element(&le.id).filter(|e| !e.is_deleted())
            && line.points().len() >= le.selected.len() + 2
        {
            let mut e = points::delete_points(line, &le.selected);
            le.selected.clear();
            if e.kind() == ElementType::Arrow {
                e = binding::follow(&e, scene, &[]);
            }
            let mut changed = vec![e];
            relayout_labels(self.measure, scene, &mut changed);
            for mut e in changed {
                bump(&mut e, rng);
                out.changed.push(e);
            }
            out.done = true;
            return out;
        }
        self.line_editor = None;
        let mut changed = self.moving_set(scene);
        for e in &mut changed {
            e.set("isDeleted", json!(true));
        }
        self.selection.clear();
        // A deleted frame's children stay, selected.
        self.release_children(scene, &mut changed);
        binding::update_arrows(scene, &mut changed);
        for mut e in changed {
            bump(&mut e, rng);
            out.changed.push(e);
        }
        out.done = !out.changed.is_empty();
        out
    }

    pub fn select_all(&mut self, scene: &Scene) {
        self.line_editor = None;
        self.cropping = None;
        self.selection = scene
            .visible()
            .filter(|e| e.container_id().is_none() && !e.is_locked())
            .map(|e| e.id().to_string())
            .collect();
    }

    /// Moves what is selected by `dx`, `dy` (arrow keys).
    pub fn nudge(&mut self, scene: &Scene, dx: f64, dy: f64, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        let set = self.dragged_set(scene);
        let mut changed: Vec<Element> = set
            .iter()
            .filter(|e| !elbow::stays(e, &set))
            .cloned()
            .collect();
        for e in &mut changed {
            e.set("x", num(e.x() + dx));
            e.set("y", num(e.y() + dy));
        }
        binding::update_arrows(scene, &mut changed);
        for mut e in changed {
            bump(&mut e, rng);
            out.changed.push(e);
        }
        out.done = !out.changed.is_empty();
        out
    }

    /// Copies of what is selected, a little further (Ctrl+D), selected
    /// instead; groups and labels copied with new ids.
    pub fn duplicate(&mut self, scene: &Scene, rng: &mut dyn Random) -> Output {
        let originals = self.dragged_set(scene);
        self.place_copies(scene, &originals, [10.0, 10.0], rng)
    }

    /// What is selected, as Excalidraw puts it on the clipboard (with labels
    /// and the pictures it shows).
    pub fn copy(&self, scene: &Scene) -> Option<String> {
        let set = self.dragged_set(scene);
        if set.is_empty() {
            return None;
        }
        let refs: Vec<&Element> = set.iter().collect();
        Some(crate::file::write_clipboard(&refs, &scene.files))
    }

    /// Pastes elements (from the clipboard: Excalidraw's or ours), centred
    /// on `at`; they get new ids and are selected.
    pub fn paste(
        &mut self,
        scene: &Scene,
        pasted: &[Element],
        at: Point,
        rng: &mut dyn Random,
    ) -> Output {
        let visible: Vec<Element> = pasted.iter().filter(|e| !e.is_deleted()).cloned().collect();
        if visible.is_empty() {
            return Output::default();
        }
        let offset = snap::paste_offset(scene, bounds::common_bounds(visible.iter()), at);
        self.tool = Tool::Selection;
        let mut out = self.place_copies(scene, &visible, offset, rng);
        self.paste_into_frame(scene, &mut out.changed, at);
        out.tool_changed = true;
        out
    }

    /// Copies of `originals` moved by `offset`, on top, with new ids (and
    /// what refers to them following), selected.
    pub(super) fn place_copies(
        &mut self,
        scene: &Scene,
        originals: &[Element],
        offset: Point,
        rng: &mut dyn Random,
    ) -> Output {
        let mut out = Output::default();
        if originals.is_empty() {
            return out;
        }
        let mut ids: HashMap<String, String> = HashMap::new();
        let mut groups: HashMap<String, String> = HashMap::new();
        for o in originals {
            ids.insert(o.id().to_string(), rng.id());
            for g in o.group_ids() {
                if !groups.contains_key(g) {
                    groups.insert(g.to_string(), rng.id());
                }
            }
        }
        let mut index = scene
            .elements
            .iter()
            .filter_map(Element::index)
            .max()
            .map(str::to_string);
        let mut selection = Vec::new();
        let mut ordered: Vec<&Element> = originals.iter().collect();
        ordered.sort_by(|a, b| a.index().cmp(&b.index()));
        for o in ordered {
            let mut e = o.clone();
            let new_id = ids[o.id()].clone();
            e.set("id", json!(new_id));
            e.set("x", num(o.x() + offset[0]));
            e.set("y", num(o.y() + offset[1]));
            e.set("seed", json!(rng.seed()));
            e.set("version", json!(1));
            e.set("isDeleted", json!(false));
            index = order::key_between(index.as_deref(), None);
            e.set("index", index.clone().map_or(Value::Null, Value::String));
            let gids: Vec<Value> = o.group_ids().iter().map(|g| json!(groups[*g])).collect();
            e.set("groupIds", Value::Array(gids));
            // References inside the copies point at the copies; the rest go.
            let container = o.container_id().and_then(|c| ids.get(c)).cloned();
            if o.container_id().is_some() {
                e.set("containerId", container.map_or(Value::Null, Value::String));
            }
            let bound: Vec<Value> = o
                .bound_elements()
                .iter()
                .filter_map(|b| ids.get(&b.id).map(|n| json!({"id": n, "type": b.kind})))
                .collect();
            e.set(
                "boundElements",
                if bound.is_empty() {
                    Value::Null
                } else {
                    Value::Array(bound)
                },
            );
            for k in ["startBinding", "endBinding"] {
                let rebound = o.get(k).and_then(Value::as_object).and_then(|b| {
                    let target = ids.get(b.get("elementId")?.as_str()?)?;
                    let mut b = b.clone();
                    b.insert("elementId".into(), json!(target));
                    Some(Value::Object(b))
                });
                if o.get(k).is_some() {
                    e.set(k, rebound.unwrap_or(Value::Null));
                }
            }
            // In a frame copied with it, the copy is in the frame's copy.
            if let Some(f) = o.frame_id().and_then(|f| ids.get(f)) {
                e.set("frameId", json!(f));
            }
            bump(&mut e, rng);
            if o.container_id().is_none_or(|c| !ids.contains_key(c)) {
                selection.push(new_id);
            }
            out.changed.push(e);
        }
        self.selection = selection;
        out.done = true;
        out
    }

    /// Sets a property on what is selected (and on new elements): a style
    /// change from the properties panel.
    pub fn set_property(
        &mut self,
        scene: &Scene,
        key: &str,
        value: Value,
        rng: &mut dyn Random,
    ) -> Output {
        if key == "arrowType" {
            return self.set_arrow_type(scene, value.as_str().unwrap_or("round"), rng);
        }
        match key {
            "strokeColor" | "backgroundColor" => {
                let selected = self.selected(scene);
                crate::sticky::pick_color(
                    &mut self.style,
                    self.tool,
                    &selected,
                    scene,
                    key,
                    &value,
                );
            }
            "fillStyle" => self.style.fill_style = value.as_str().unwrap_or_default().to_string(),
            "strokeWidth" => self.style.stroke_width = value.as_f64().unwrap_or(2.0),
            "strokeStyle" => {
                self.style.stroke_style = value.as_str().unwrap_or_default().to_string()
            }
            "roughness" => self.style.roughness = value.as_f64().unwrap_or(1.0),
            "opacity" => self.style.opacity = value.as_f64().unwrap_or(100.0),
            "fontFamily" => self.style.font_family = value.as_f64().unwrap_or(5.0) as u32,
            "fontSize" => self.style.font_size = value.as_f64().unwrap_or(20.0),
            "textAlign" => self.style.text_align = value.as_str().unwrap_or("left").to_string(),
            "startArrowhead" => self.style.start_arrowhead = value.as_str().map(str::to_string),
            "endArrowhead" => self.style.end_arrowhead = value.as_str().map(str::to_string),
            _ => {}
        }
        let mut out = Output::default();
        let selected: Vec<String> = self.selection.clone();
        let mut changed = Vec::new();
        for e in scene.visible() {
            // A shape's label takes its text properties.
            let label_of_selected = e
                .container_id()
                .is_some_and(|c| selected.iter().any(|s| s == c));
            if !(selected.iter().any(|s| s == e.id()) || label_of_selected) || e.is_locked() {
                continue;
            }
            let applies = match key {
                "fontFamily" | "fontSize" | "textAlign" => e.kind() == ElementType::Text,
                "startArrowhead" | "endArrowhead" => e.kind() == ElementType::Arrow,
                "backgroundColor" | "fillStyle" => e.kind() != ElementType::Text,
                _ => !label_of_selected || key == "strokeColor" || key == "opacity",
            };
            if !applies {
                continue;
            }
            let mut c = e.clone();
            c.set(key, value.clone());
            if key == "fontFamily" {
                let lh = crate::fonts::get(value.as_f64().unwrap_or(5.0) as u32).line_height;
                c.set("lineHeight", num(lh));
            }
            crate::sticky::keep_property(e, &mut c, scene, key);
            if c == *e {
                continue;
            }
            changed.push(c);
        }
        if matches!(key, "fontFamily" | "fontSize") {
            self.relayout(scene, &mut changed);
        }
        // An elbow arrow makes room for its arrowheads.
        if matches!(key, "startArrowhead" | "endArrowhead") {
            for c in changed.iter_mut().filter(|c| c.is_elbowed()) {
                *c = elbow::route(c, scene, &[]);
            }
        }
        for mut c in changed {
            bump(&mut c, rng);
            out.changed.push(c);
        }
        out.done = !out.changed.is_empty();
        out
    }

    /// Sharp, curved (`round`) or elbow arrows: those selected are made so
    /// (Excalidraw's `changeArrowType`), and new ones.
    pub fn set_arrow_type(&mut self, scene: &Scene, kind: &str, rng: &mut dyn Random) -> Output {
        self.style.arrow_type = kind.to_string();
        let mut out = Output::default();
        for e in self.selected(scene) {
            if e.kind() == ElementType::Arrow && !e.is_locked() {
                let mut c = elbow::set_type(e, scene, kind);
                bump(&mut c, rng);
                out.changed.push(c);
            }
        }
        out.done = !out.changed.is_empty();
        out
    }

    /// Rounded or sharp edges for what is selected (and new elements).
    pub fn set_round_edges(&mut self, scene: &Scene, round: bool, rng: &mut dyn Random) -> Output {
        self.style.round_edges = round;
        let mut out = Output::default();
        for e in self.selected(scene) {
            if !crate::shape::can_change_roundness(&e.kind()) || e.is_locked() {
                continue;
            }
            let value = if round {
                let kind = if matches!(e.kind(), ElementType::Rectangle | ElementType::Image) {
                    crate::scene::roundness::ADAPTIVE_RADIUS
                } else {
                    crate::scene::roundness::PROPORTIONAL_RADIUS
                };
                json!({"type": kind})
            } else {
                Value::Null
            };
            let mut c = e.clone();
            c.set("roundness", value);
            bump(&mut c, rng);
            out.changed.push(c);
        }
        out.done = !out.changed.is_empty();
        out
    }

    /// Moves what is selected in the stacking order: one step (`forward`),
    /// or all the way (`all`).
    pub fn reorder(
        &mut self,
        scene: &Scene,
        forward: bool,
        all: bool,
        rng: &mut dyn Random,
    ) -> Output {
        let mut out = Output::default();
        let moving: BTreeSet<String> = self
            .dragged_set(scene)
            .iter()
            .map(|e| e.id().to_string())
            .collect();
        if moving.is_empty() {
            return out;
        }
        let order: Vec<&Element> = scene.elements.iter().collect();
        let others: Vec<&Element> = order
            .iter()
            .copied()
            .filter(|e| !moving.contains(e.id()))
            .collect();
        let picked: Vec<&Element> = order
            .iter()
            .copied()
            .filter(|e| moving.contains(e.id()))
            .collect();
        // Where they go among the others: their neighbours' indices.
        let (below, above) = if all {
            if forward {
                (others.last().and_then(|e| e.index()), None)
            } else {
                (None, others.first().and_then(|e| e.index()))
            }
        } else {
            let first = order
                .iter()
                .position(|e| moving.contains(e.id()))
                .unwrap_or(0);
            let last = order
                .iter()
                .rposition(|e| moving.contains(e.id()))
                .unwrap_or(0);
            if forward {
                // Past the next element that is there above the topmost.
                let next = order[last + 1..]
                    .iter()
                    .position(|e| !e.is_deleted() && !moving.contains(e.id()));
                match next {
                    Some(k) => {
                        let at = others
                            .iter()
                            .position(|o| o.id() == order[last + 1 + k].id())
                            .unwrap_or(0);
                        (
                            others[at].index(),
                            others.get(at + 1).and_then(|e| e.index()),
                        )
                    }
                    None => return out,
                }
            } else {
                let prev = order[..first]
                    .iter()
                    .rposition(|e| !e.is_deleted() && !moving.contains(e.id()));
                match prev {
                    Some(k) => {
                        let at = others
                            .iter()
                            .position(|o| o.id() == order[k].id())
                            .unwrap_or(0);
                        (
                            at.checked_sub(1).and_then(|i| others[i].index()),
                            others[at].index(),
                        )
                    }
                    None => return out,
                }
            }
        };
        let Some(keys) = order::keys_between(below, above, picked.len()) else {
            return out;
        };
        for (e, k) in picked.iter().zip(keys) {
            let mut c = (*e).clone();
            c.set("index", json!(k));
            bump(&mut c, rng);
            out.changed.push(c);
        }
        out.done = true;
        out
    }

    /// Groups what is selected (Ctrl+G).
    pub fn group(&mut self, scene: &Scene, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        let selected = self.selected(scene);
        if selected.len() < 2 {
            return out;
        }
        let g = rng.id();
        for e in selected {
            let mut c = e.clone();
            let mut ids: Vec<Value> = e.group_ids().iter().map(|x| json!(x)).collect();
            ids.push(json!(g));
            c.set("groupIds", Value::Array(ids));
            bump(&mut c, rng);
            out.changed.push(c);
        }
        out.done = true;
        out
    }

    /// Ungroups what is selected: its outermost groups (Ctrl+Shift+G).
    pub fn ungroup(&mut self, scene: &Scene, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        let groups: BTreeSet<String> = self
            .selected(scene)
            .iter()
            .filter_map(|e| outer_group(e).map(str::to_string))
            .collect();
        for e in self.selected(scene) {
            let ids: Vec<&str> = e.group_ids();
            if ids.last().is_some_and(|g| groups.contains(*g)) {
                let mut c = e.clone();
                let kept: Vec<Value> = ids[..ids.len() - 1].iter().map(|x| json!(x)).collect();
                c.set("groupIds", Value::Array(kept));
                bump(&mut c, rng);
                out.changed.push(c);
            }
        }
        out.done = !out.changed.is_empty();
        out
    }

    /// Locks or unlocks what is selected (Ctrl+Shift+L).
    pub fn toggle_lock(&mut self, scene: &Scene, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        let selected = self.selected(scene);
        let lock = !selected.iter().all(|e| e.is_locked());
        for e in selected {
            let mut c = e.clone();
            c.set("locked", json!(lock));
            bump(&mut c, rng);
            out.changed.push(c);
        }
        if lock {
            self.selection.clear();
        }
        out.done = !out.changed.is_empty();
        out
    }

    /// Lines up what is selected: `left`, `center`, `right`, `top`,
    /// `middle` or `bottom` of the selection's box.
    pub fn align(&mut self, scene: &Scene, how: &str, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        let units = self.units(scene);
        if units.len() < 2 {
            return out;
        }
        let all: Vec<&Element> = units.iter().flatten().collect();
        let [x1, y1, x2, y2] = bounds::common_bounds(all.iter().copied());
        for unit in &units {
            let [ux1, uy1, ux2, uy2] = bounds::common_bounds(unit.iter());
            let (dx, dy) = match how {
                "left" => (x1 - ux1, 0.0),
                "right" => (x2 - ux2, 0.0),
                "center" => ((x1 + x2) / 2.0 - (ux1 + ux2) / 2.0, 0.0),
                "top" => (0.0, y1 - uy1),
                "bottom" => (0.0, y2 - uy2),
                _ => (0.0, (y1 + y2) / 2.0 - (uy1 + uy2) / 2.0),
            };
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            for e in unit {
                let mut c = e.clone();
                c.set("x", num(e.x() + dx));
                c.set("y", num(e.y() + dy));
                bump(&mut c, rng);
                out.changed.push(c);
            }
        }
        arrows_follow(scene, &mut out, rng);
        out.done = !out.changed.is_empty();
        out
    }

    /// Spaces what is selected evenly, across (`horizontal`) or down.
    pub fn distribute(&mut self, scene: &Scene, horizontal: bool, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        let mut units: Vec<(Vec<Element>, [f64; 4])> = self
            .units(scene)
            .into_iter()
            .map(|u| {
                let b = bounds::common_bounds(u.iter());
                (u, b)
            })
            .collect();
        if units.len() < 3 {
            return out;
        }
        let (lo, hi) = if horizontal { (0, 2) } else { (1, 3) };
        units.sort_by(|a, b| a.1[lo].total_cmp(&b.1[lo]));
        let start = units.iter().map(|u| u.1[lo]).fold(f64::INFINITY, f64::min);
        let end = units
            .iter()
            .map(|u| u.1[hi])
            .fold(f64::NEG_INFINITY, f64::max);
        let total: f64 = units.iter().map(|u| u.1[hi] - u.1[lo]).sum();
        let gap = (end - start - total) / (units.len() - 1) as f64;
        let mut at = start;
        for (unit, b) in &units {
            let d = at - b[lo];
            at += b[hi] - b[lo] + gap;
            if d.abs() < 1e-9 {
                continue;
            }
            for e in unit {
                let mut c = e.clone();
                if horizontal {
                    c.set("x", num(e.x() + d));
                } else {
                    c.set("y", num(e.y() + d));
                }
                bump(&mut c, rng);
                out.changed.push(c);
            }
        }
        arrows_follow(scene, &mut out, rng);
        out.done = !out.changed.is_empty();
        out
    }

    /// What is selected, as units that move together: a group, or an
    /// element with its label.
    fn units(&self, scene: &Scene) -> Vec<Vec<Element>> {
        let set = self.moving_set(scene);
        let mut units: Vec<(Option<String>, Vec<Element>)> = Vec::new();
        for e in &set {
            if e.container_id()
                .is_some_and(|c| set.iter().any(|o| o.id() == c))
            {
                continue;
            }
            let key = outer_group(e).map(str::to_string);
            let mut members = vec![e.clone()];
            for b in e.bound_elements() {
                if let Some(t) = set.iter().find(|o| o.id() == b.id) {
                    members.push(t.clone());
                }
            }
            match key
                .as_ref()
                .and_then(|k| units.iter_mut().find(|u| u.0.as_deref() == Some(k)))
            {
                Some(u) => u.1.extend(members),
                None => units.push((key, members)),
            }
        }
        units.into_iter().map(|u| u.1).collect()
    }
}
