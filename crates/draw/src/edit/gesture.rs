use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::transform::{Handle, ResizeMode};
use super::{
    Editor, Gesture, Mods, Output, Random, Tool, bind_dragged_ends, binding, bump, crop, elbow,
    frame, hit, label, new, outer_group, points, relayout_labels, snap, transform,
};
use crate::bounds;
use crate::geom::{self, Point};
use crate::scene::{Element, ElementType, Scene, num};

impl Editor {
    /// The pointer went down at `p` (drawing coordinates).
    pub fn pointer_down(
        &mut self,
        scene: &Scene,
        p: Point,
        pressure: Option<f64>,
        mods: Mods,
        zoom: f64,
        rng: &mut dyn Random,
    ) -> Output {
        self.zoom = zoom;
        let mut out = Output::default();
        // An elbow arrow made by clicks has only its ends: the second click
        // ends it (hovering there may have counted as dragging).
        if let Some(Gesture::Linear { id, points, .. }) = &self.gesture
            && let Some(e) = scene.element(id).filter(|e| e.is_elbowed())
        {
            let id = id.clone();
            let mut s2 = scene.clone();
            if let Some(slot) = s2.elements.iter_mut().find(|x| x.id() == id) {
                *slot = elbow::drag(e, scene, points[0], p);
            }
            return self.finish_linear(&s2, &id, rng);
        }
        // A line or arrow made point by point: each click adds one.
        if let Some(Gesture::Linear {
            id,
            points,
            dragged: false,
            ..
        }) = &mut self.gesture
        {
            let n = points.len();
            let id = id.clone();
            if n >= 3 && geom::distance(points[n - 2], p) < 10.0 / zoom {
                // Clicking the last point again ends it.
                points.pop();
                let mut s2 = scene.clone();
                if let Some(e) = s2.elements.iter_mut().find(|e| e.id() == id) {
                    new::normalize_points(e, points);
                }
                return self.finish_linear(&s2, &id, rng);
            }
            // The click places the point; the next one follows the pointer.
            let p = snap::grid_point(p, snap::grid_size(scene, mods.ctrl));
            points[n - 1] = p;
            points.push(p);
            if let Some(mut e) = scene.element(&id).cloned() {
                new::normalize_points(&mut e, points);
                bump(&mut e, rng);
                out.changed.push(e);
            }
            return out;
        }
        self.snap.clear();
        match self.tool {
            Tool::Hand | Tool::Laser | Tool::Image => {}
            Tool::Selection => {
                // A picture being cropped: its handles crop it, dragging
                // inside moves it within its crop; elsewhere ends it.
                if let Some((id, _)) = self.cropping.clone() {
                    if let Some(e) = scene.element(&id).filter(|e| !e.is_deleted()).cloned() {
                        let f = transform::frame(&[&e]);
                        if let Some(h) = f
                            .and_then(|f| transform::handle_at(&f, p, zoom))
                            .filter(|h| *h != Handle::Rotation)
                        {
                            self.gesture = Some(Gesture::Crop {
                                original: e,
                                handle: h,
                            });
                            return out;
                        }
                        let [lx, ly] = hit::local(&e, p);
                        if lx >= 0.0 && ly >= 0.0 && lx <= e.width() && ly <= e.height() {
                            self.gesture = Some(Gesture::CropPan {
                                original: e,
                                start: p,
                            });
                            return out;
                        }
                    }
                    self.cropping = None;
                }
                // The middle of a segment of the elbow arrow selected.
                if let [a] = self.selected(scene).as_slice()
                    && a.is_elbowed()
                    && !a.is_locked()
                    && let Some(index) = elbow::segment_at(a, p, zoom)
                {
                    let id = a.id().to_string();
                    self.gesture = Some(Gesture::Segment { id, index });
                    return out;
                }
                // The selected line's or arrow's points, and its label.
                if let Some(line) = self.single_linear(scene).cloned() {
                    if let Some(g) = self.line_pointer_down(scene, &line, p, mods, zoom) {
                        self.gesture = Some(g);
                        return out;
                    }
                    if let Some(le) = self.line_editor.as_mut() {
                        if hit::hits(&line, p, zoom) {
                            if !mods.shift {
                                le.selected.clear();
                            }
                        } else {
                            // A click off the line ends editing it.
                            self.line_editor = None;
                        }
                    }
                }
                if let Some(f) = self.frame(scene)
                    && let Some(h) =
                        transform::handle_at(&f, p, zoom).filter(|h| self.can_use(scene, *h))
                {
                    let originals = self.moving_set(scene);
                    self.gesture = Some(if h == Handle::Rotation {
                        Gesture::Rotating {
                            start: p,
                            frame: f,
                            originals,
                        }
                    } else {
                        // The pointer is a little off the corner it took:
                        // the corner keeps that distance.
                        let [x1, y1, x2, y2] = f.bounds;
                        let local = geom::rotate(p, f.center(), -f.angle);
                        let corner = [
                            match h {
                                Handle::W | Handle::NW | Handle::SW => x1,
                                Handle::E | Handle::NE | Handle::SE => x2,
                                _ => local[0],
                            },
                            match h {
                                Handle::N | Handle::NW | Handle::NE => y1,
                                Handle::S | Handle::SW | Handle::SE => y2,
                                _ => local[1],
                            },
                        ];
                        let offset = [corner[0] - local[0], corner[1] - local[1]];
                        Gesture::Resizing {
                            handle: h,
                            frame: f,
                            originals,
                            offset,
                        }
                    });
                    return out;
                }
                // Inside the selection's box drags it.
                let in_selection = self.frame(scene).is_some_and(|f| {
                    let [x, y] = geom::rotate(p, f.center(), -f.angle);
                    let [x1, y1, x2, y2] = f.bounds;
                    x >= x1 && x <= x2 && y >= y1 && y <= y2
                });
                match hit::element_at(scene, p, zoom, false) {
                    Some(e) if !in_selection || self.is_selected(e.id()) => {
                        if mods.shift && self.is_selected(e.id()) {
                            let gone: Vec<String> = match outer_group(e) {
                                Some(g) => scene
                                    .visible()
                                    .filter(|o| o.group_ids().contains(&g))
                                    .map(|o| o.id().to_string())
                                    .collect(),
                                None => vec![e.id().to_string()],
                            };
                            self.selection.retain(|s| !gone.contains(s));
                            return out;
                        }
                        if !self.is_selected(e.id()) {
                            self.select_with_group(scene, e, mods.shift);
                        }
                        self.gesture = Some(Gesture::Moving {
                            start: p,
                            originals: self.dragged_set(scene),
                            moved: false,
                            copy: mods.alt,
                        });
                    }
                    _ if in_selection => {
                        self.gesture = Some(Gesture::Moving {
                            start: p,
                            originals: self.dragged_set(scene),
                            moved: false,
                            copy: mods.alt,
                        });
                    }
                    _ => {
                        self.line_editor = None;
                        let before = if mods.shift {
                            self.selection.clone()
                        } else {
                            Vec::new()
                        };
                        self.selection = before.clone();
                        self.gesture = Some(Gesture::BoxSelecting {
                            start: p,
                            current: p,
                            before,
                        });
                    }
                }
            }
            Tool::Eraser => {
                let mut ids = BTreeSet::new();
                if let Some(e) = hit::element_at(scene, p, zoom, false) {
                    ids.insert(e.id().to_string());
                }
                self.gesture = Some(Gesture::Erasing { ids });
            }
            Tool::Text => {
                // On a text: edit it; elsewhere: a new one.
                if let Some(e) =
                    hit::element_at(scene, p, zoom, false).filter(|e| e.kind() == ElementType::Text)
                {
                    self.selection = vec![e.id().to_string()];
                    self.editing_text = Some(e.id().to_string());
                    out.edit_text = Some(e.id().to_string());
                    return out;
                }
                let mut t = new::text(p[0], p[1], "", &self.style, &|_, _| 0.0, rng);
                // Centred on the pointer's line, as Excalidraw places it.
                let line =
                    self.style.font_size * crate::fonts::get(self.style.font_family).line_height;
                t.set("y", num(p[1] - line / 2.0));
                self.place_new(scene, &mut t, [p[0], p[1] - line / 2.0]);
                let id = t.id().to_string();
                self.selection = vec![id.clone()];
                self.editing_text = Some(id.clone());
                out.changed.push(t);
                out.edit_text = Some(id);
            }
            Tool::Freedraw => {
                let mut e = new::freedraw(p[0], p[1], pressure, &self.style, rng);
                self.place_new(scene, &mut e, p);
                self.gesture = Some(Gesture::Pen {
                    id: e.id().to_string(),
                    points: vec![p],
                    pressures: pressure.into_iter().collect(),
                });
                self.selection.clear();
                out.changed.push(e);
            }
            Tool::Arrow | Tool::Line => {
                let kind = if self.tool == Tool::Arrow {
                    ElementType::Arrow
                } else {
                    ElementType::Line
                };
                let p = snap::grid_point(p, snap::grid_size(scene, mods.ctrl));
                let mut e = new::linear(kind, p[0], p[1], &self.style, rng);
                self.place_new(scene, &mut e, p);
                new::normalize_points(&mut e, &[p, p]);
                self.gesture = Some(Gesture::Linear {
                    id: e.id().to_string(),
                    points: vec![p, p],
                    dragged: false,
                    pressed: true,
                });
                self.selection.clear();
                out.changed.push(e);
            }
            tool => {
                let kind = tool.shape().expect("a shape tool");
                self.snap.hover(scene, p, mods.ctrl, zoom);
                let p = snap::grid_point(p, snap::grid_size(scene, mods.ctrl));
                let mut e = new::shape(kind, p[0], p[1], &self.style, rng);
                self.place_new(scene, &mut e, p);
                self.gesture = Some(Gesture::Creating {
                    id: e.id().to_string(),
                    origin: p,
                });
                self.selection.clear();
                out.changed.push(e);
            }
        }
        out
    }

    /// The pointer moved to `p` (with a button down, or while a line is
    /// made point by point).
    pub fn pointer_move(
        &mut self,
        scene: &Scene,
        p: Point,
        pressure: Option<f64>,
        mods: Mods,
        zoom: f64,
        rng: &mut dyn Random,
    ) -> Output {
        self.zoom = zoom;
        let mut out = Output::default();
        // Alt+drag: copies of what is dragged are made in place and moved,
        // once it really moves.
        if let Some(Gesture::Moving {
            start,
            originals,
            copy: true,
            ..
        }) = &self.gesture
            && geom::distance(p, *start) * zoom >= 2.0
        {
            let set = originals.clone();
            let made = self.place_copies(scene, &set, [0.0, 0.0], rng).changed;
            if let Some(Gesture::Moving {
                originals, copy, ..
            }) = self.gesture.as_mut()
            {
                *originals = made.clone();
                *copy = false;
            }
            let mut s2 = scene.clone();
            s2.elements.extend(made);
            return self.pointer_move(&s2, p, pressure, mods, zoom, rng);
        }
        let Some(g) = self.gesture.as_mut() else {
            // A shape tool shows where a new shape would start, snapped.
            match self.tool.shape() {
                Some(_) => self.snap.hover(scene, p, mods.ctrl, zoom),
                None => self.snap.clear(),
            }
            self.hover_frame(scene, p);
            return out;
        };
        match g {
            Gesture::Creating { id, origin } => {
                let Some(mut e) = scene.element(id).cloned() else {
                    return out;
                };
                let p = self.snap.new_corner(scene, id, *origin, p, mods.ctrl, zoom);
                let (mut w, mut h) = (p[0] - origin[0], p[1] - origin[1]);
                // Notes are drawn square; Shift frees them.
                if mods.shift != crate::sticky::is_note(&e) {
                    let s = w.abs().max(h.abs());
                    w = s * w.signum();
                    h = s * h.signum();
                }
                let (x, y, w, h) = if mods.alt {
                    (
                        origin[0] - w.abs(),
                        origin[1] - h.abs(),
                        w.abs() * 2.0,
                        h.abs() * 2.0,
                    )
                } else {
                    (
                        origin[0].min(origin[0] + w),
                        origin[1].min(origin[1] + h),
                        w.abs(),
                        h.abs(),
                    )
                };
                // Moved as its first corner was to snap.
                let [x, y] = [x + self.snap.origin()[0], y + self.snap.origin()[1]];
                self.snap.show_box(scene, [x, y, x + w, y + h], mods.ctrl);
                e.set("x", num(x));
                e.set("y", num(y));
                e.set("width", num(w));
                e.set("height", num(h));
                bump(&mut e, rng);
                out.changed.push(e);
            }
            Gesture::Linear {
                id,
                points,
                dragged,
                pressed,
            } => {
                let Some(mut e) = scene.element(id).cloned() else {
                    return out;
                };
                let n = points.len();
                if e.is_elbowed() {
                    // Routed from its start to the pointer.
                    points[n - 1] = p;
                    if *pressed && geom::distance(points[0], p) > 4.0 / zoom {
                        *dragged = true;
                    }
                    let mut e = elbow::drag(&e, scene, points[0], p);
                    bump(&mut e, rng);
                    out.changed.push(e);
                    return out;
                }
                let anchor = points[n - 2];
                let p = snap::grid_point(p, snap::grid_size(scene, mods.ctrl));
                let mut q = p;
                if mods.shift {
                    // In steps of 15°.
                    let (dx, dy) = (p[0] - anchor[0], p[1] - anchor[1]);
                    let len = dx.hypot(dy);
                    let step = std::f64::consts::PI / 12.0;
                    let a = (dy.atan2(dx) / step).round() * step;
                    q = [anchor[0] + len * a.cos(), anchor[1] + len * a.sin()];
                }
                points[n - 1] = q;
                if *pressed && n == 2 && geom::distance(points[0], q) > 4.0 / zoom {
                    *dragged = true;
                }
                new::normalize_points(&mut e, points);
                bump(&mut e, rng);
                out.changed.push(e);
            }
            Gesture::Pen {
                id,
                points,
                pressures,
            } => {
                let Some(mut e) = scene.element(id).cloned() else {
                    return out;
                };
                points.push(p);
                if let Some(pr) = pressure {
                    pressures.push(pr);
                }
                let [ox, oy] = points[0];
                let rel: Vec<Value> = points
                    .iter()
                    .map(|[x, y]| json!([num(x - ox), num(y - oy)]))
                    .collect();
                let (mut x0, mut y0, mut x1, mut y1) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
                for [x, y] in points.iter() {
                    x0 = x0.min(x - ox);
                    y0 = y0.min(y - oy);
                    x1 = x1.max(x - ox);
                    y1 = y1.max(y - oy);
                }
                e.set("points", Value::Array(rel));
                e.set(
                    "pressures",
                    json!(pressures.iter().map(|p| num(*p)).collect::<Vec<_>>()),
                );
                e.set("width", num(x1 - x0));
                e.set("height", num(y1 - y0));
                bump(&mut e, rng);
                out.changed.push(e);
            }
            Gesture::Moving {
                start,
                originals,
                moved,
                ..
            } => {
                let (dx, dy) = (p[0] - start[0], p[1] - start[1]);
                if !*moved && dx.hypot(dy) * zoom < 2.0 {
                    return out;
                }
                *moved = true;
                // Shift moves along one axis.
                let (dx, dy) = if mods.shift {
                    if dx.abs() > dy.abs() {
                        (dx, 0.0)
                    } else {
                        (0.0, dy)
                    }
                } else {
                    (dx, dy)
                };
                let [dx, dy] = self.snap.moved(scene, originals, [dx, dy], mods.ctrl, zoom);
                let ids: Vec<&str> = originals.iter().map(Element::id).collect();
                let mut changed: Vec<Element> = Vec::new();
                for o in originals.iter() {
                    if elbow::stays(o, originals) {
                        continue;
                    }
                    let mut e = o.clone();
                    e.set("x", num(o.x() + dx));
                    e.set("y", num(o.y() + dy));
                    // An arrow dragged without what it is attached to lets go.
                    if o.kind() == ElementType::Arrow {
                        for k in ["startBinding", "endBinding"] {
                            let attached_to = o
                                .get(k)
                                .and_then(|b| b.get("elementId"))
                                .and_then(Value::as_str);
                            if attached_to.is_some_and(|t| !ids.contains(&t)) {
                                e.set(k, Value::Null);
                            }
                        }
                    }
                    changed.push(e);
                }
                binding::update_arrows(scene, &mut changed);
                for mut e in changed {
                    bump(&mut e, rng);
                    out.changed.push(e);
                }
                self.drag_frame(scene, p);
            }
            Gesture::Resizing {
                handle,
                frame,
                originals,
                offset,
            } => {
                // Labels aren't scaled: they are laid out in their shapes again.
                let ids: Vec<&str> = originals.iter().map(Element::id).collect();
                let shapes: Vec<Element> = originals
                    .iter()
                    .filter(|e| e.container_id().is_none_or(|c| !ids.contains(&c)))
                    .cloned()
                    .collect();
                // A text keeps its proportions, a note's corner too unless Shift.
                let mode = ResizeMode {
                    keep_ratio: (mods.shift
                        != crate::sticky::proportional_by_default(&shapes, *handle))
                        || shapes.iter().any(|e| e.kind() == ElementType::Text),
                    from_center: mods.alt,
                };
                // The pointer in the frame's space, plus the offset, turned back.
                let local = geom::rotate(p, frame.center(), -frame.angle);
                let target = geom::rotate(
                    [local[0] + offset[0], local[1] + offset[1]],
                    frame.center(),
                    frame.angle,
                );
                let target = self
                    .snap
                    .resized(scene, originals, frame, *handle, target, mods.ctrl, zoom);
                let measure = &self.measure;
                let mut changed =
                    crate::sticky::resize_alone(originals, frame, *handle, target, mode, measure)
                        .unwrap_or_else(|| {
                            let mut c = transform::resize(&shapes, frame, *handle, target, mode);
                            crate::sticky::after_resize(originals, &mut c, *handle, mode, measure);
                            c
                        });
                self.snap
                    .show_box(scene, bounds::common_bounds(changed.iter()), mods.ctrl);
                self.relayout(scene, &mut changed);
                elbow::transformed(scene, &mut changed, false);
                binding::update_arrows(scene, &mut changed);
                for mut e in changed {
                    bump(&mut e, rng);
                    out.changed.push(e);
                }
            }
            Gesture::Rotating {
                start,
                frame,
                originals,
            } => {
                let mut changed = transform::rotate(originals, frame, *start, p, mods.shift);
                elbow::transformed(scene, &mut changed, true);
                binding::update_arrows(scene, &mut changed);
                for mut e in changed {
                    bump(&mut e, rng);
                    out.changed.push(e);
                }
            }
            Gesture::Points {
                original,
                indices,
                grabbed,
                offset,
                origin,
                moved,
                insert,
                ..
            } => {
                // A handle halfway along takes a real drag to add a point.
                let threshold = if insert.is_some() { 10.0 } else { 0.5 };
                if !*moved && geom::distance(p, *origin) * zoom < threshold {
                    return out;
                }
                *moved = true;
                let base = match insert {
                    Some((at, m)) => points::insert_point(original, *at, *m),
                    None => original.clone(),
                };
                let pts = base.points();
                if pts.len() < 2 || *grabbed >= pts.len() {
                    return out;
                }
                // On the grid, if it's on (not for elbow arrows).
                let grid = snap::grid_size(scene, mods.ctrl).filter(|_| !points::is_elbow(&base));
                let at = snap::grid_point([p[0] - offset[0], p[1] - offset[1]], grid);
                let mut to = points::local(&base, at);
                if mods.shift && indices.len() == 1 {
                    let pivot = pts[if *grabbed == 0 { 1 } else { *grabbed - 1 }];
                    to = points::locked_angle(pivot, to);
                }
                let from = pts[*grabbed];
                let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
                let last = pts.len() - 1;
                let ends = [indices.contains(&0), indices.contains(&last)];
                let mut e = if points::is_elbow(&base) {
                    // An elbow arrow's end: routed again to where it goes.
                    let g = points::global(&base);
                    let (mut s, mut t) = (g[0], g[last]);
                    if *grabbed == 0 {
                        s = at;
                    } else {
                        t = at;
                    }
                    elbow::drag(&base, scene, s, t)
                } else {
                    let moves: Vec<(usize, Point)> = indices
                        .iter()
                        .filter_map(|&i| pts.get(i).map(|q| (i, [q[0] + dx, q[1] + dy])))
                        .collect();
                    points::move_points(&base, &moves)
                };
                let mut changed = Vec::new();
                if e.kind() == ElementType::Arrow {
                    let (a, shapes, hover) = bind_dragged_ends(
                        scene,
                        original,
                        &e,
                        ends,
                        zoom,
                        rng.now(),
                        self.bind_hover.take(),
                    );
                    e = a;
                    changed = shapes;
                    self.bind_hover = hover;
                }
                changed.insert(0, e);
                relayout_labels(self.measure, scene, &mut changed);
                for mut e in changed {
                    bump(&mut e, rng);
                    out.changed.push(e);
                }
            }
            Gesture::Crop { original, handle } => {
                let natural = self
                    .cropping
                    .as_ref()
                    .map_or((original.width(), original.height()), |(_, n)| *n);
                let mut c = crop::crop(original, *handle, natural, p, mods.shift, mods.alt);
                bump(&mut c, rng);
                out.changed.push(c);
            }
            Gesture::CropPan { original, start } => {
                let mut c = crop::pan(original, [p[0] - start[0], p[1] - start[1]]);
                bump(&mut c, rng);
                out.changed.push(c);
            }
            Gesture::Label {
                id,
                arrow,
                offset,
                moved,
            } => {
                *moved = true;
                let at = [p[0] - offset[0], p[1] - offset[1]];
                if let (Some(t), Some(text)) = (points::parameter_at(arrow, at), scene.element(id))
                {
                    let mut text = text.clone();
                    text.set("labelPosition", num(t));
                    let (mut laid, _) = label::layout(arrow, &text, &self.measure);
                    bump(&mut laid, rng);
                    out.changed.push(laid);
                }
            }
            Gesture::BoxSelecting {
                start,
                current,
                before,
            } => {
                *current = p;
                let inside = hit::elements_in(scene, [start[0], start[1], p[0], p[1]]);
                let mut sel = before.clone();
                let mut groups = Vec::new();
                for e in inside {
                    if let Some(g) = outer_group(e) {
                        groups.push(g.to_string());
                    }
                    if !sel.iter().any(|s| s == e.id()) {
                        sel.push(e.id().to_string());
                    }
                }
                // A group is selected whole.
                for e in scene.visible() {
                    if outer_group(e).is_some_and(|g| groups.iter().any(|x| x == g))
                        && !sel.iter().any(|s| s == e.id())
                    {
                        sel.push(e.id().to_string());
                    }
                }
                self.selection = sel;
            }
            Gesture::Erasing { ids } => {
                if let Some(e) = hit::element_at(scene, p, zoom, false) {
                    ids.insert(e.id().to_string());
                }
            }
            Gesture::Segment { id, index } => {
                let Some(a) = scene.element(id) else {
                    return out;
                };
                let (mut a, now) = elbow::move_segment(a, scene, *index, p);
                *index = now;
                bump(&mut a, rng);
                out.changed.push(a);
            }
        }
        out
    }

    /// The pointer went up at `p`.
    pub fn pointer_up(&mut self, scene: &Scene, p: Point, rng: &mut dyn Random) -> Output {
        let mut out = Output::default();
        self.snap.clear();
        self.frame_to_highlight = None;
        let Some(g) = self.gesture.take() else {
            return out;
        };
        match g {
            Gesture::Creating { id, origin } => {
                let Some(e) = scene.element(&id) else {
                    return out;
                };
                if crate::sticky::is_note(e) {
                    return self.finish_sticky_note(scene, e, origin, rng);
                }
                if e.width() < 1.0 || e.height() < 1.0 {
                    // A click, not a drag: nothing made.
                    let mut gone = e.clone();
                    gone.set("isDeleted", json!(true));
                    bump(&mut gone, rng);
                    out.changed.push(gone);
                    out.done = true;
                    return out;
                }
                // A frame takes in what is wholly in it.
                if frame::is_frame(e) {
                    for mut c in self.frame_drawn(scene, e) {
                        bump(&mut c, rng);
                        out.changed.push(c);
                    }
                }
                self.selection = vec![id];
                out.done = true;
                if !self.tool_locked {
                    self.tool = Tool::Selection;
                    out.tool_changed = true;
                }
            }
            Gesture::Linear {
                id,
                mut points,
                dragged,
                ..
            } => {
                if dragged || points.len() > 2 {
                    if !dragged {
                        // Point by point: keep going until it is ended.
                        self.gesture = Some(Gesture::Linear {
                            id,
                            points,
                            dragged,
                            pressed: false,
                        });
                        return out;
                    }
                    points.dedup();
                    return self.finish_linear(scene, &id, rng);
                }
                // A click: the line goes on point by point.
                points[1] = p;
                self.gesture = Some(Gesture::Linear {
                    id,
                    points,
                    dragged: false,
                    pressed: false,
                });
            }
            Gesture::Pen { .. } => out.done = true,
            Gesture::Moving {
                moved, originals, ..
            } => {
                // Dropped in a frame, or out of one.
                if moved {
                    for mut c in self.dropped(scene, p) {
                        bump(&mut c, rng);
                        out.changed.push(c);
                    }
                }
                out.done = moved;
                if moved {
                    // Elbow arrows tidied: segments that came to line up merged.
                    let ids: Vec<&str> = originals.iter().map(Element::id).collect();
                    for mut a in elbow::tidy(scene, &ids) {
                        bump(&mut a, rng);
                        out.changed.push(a);
                    }
                }
            }
            Gesture::Segment { id, .. } => {
                for mut a in elbow::tidy(scene, &[&id]) {
                    bump(&mut a, rng);
                    out.changed.push(a);
                }
                out.done = true;
            }
            Gesture::Points {
                original,
                indices,
                grabbed,
                moved,
                keep,
                ..
            } => {
                self.bind_hover = None;
                // A click (no drag) on one of the selected points selects
                // just it.
                if !moved
                    && !keep
                    && let Some(le) = self.line_editor.as_mut()
                {
                    le.selected = vec![grabbed];
                }
                if moved {
                    // A line whose ends meet closes.
                    if let Some(mut closed) = scene
                        .element(original.id())
                        .and_then(|e| points::close_if_loop(e, &indices, self.zoom))
                    {
                        bump(&mut closed, rng);
                        out.changed.push(closed);
                    }
                    if let Some(le) = self.line_editor.as_mut() {
                        le.selected = indices;
                    }
                    out.done = true;
                }
            }
            Gesture::Label { moved, .. } => out.done = moved,
            Gesture::Crop { .. } | Gesture::CropPan { .. } => out.done = true,
            Gesture::Resizing { .. } => {
                for mut c in self.frames_resized(scene) {
                    bump(&mut c, rng);
                    out.changed.push(c);
                }
                out.done = true;
            }
            Gesture::Rotating { .. } => out.done = true,
            Gesture::BoxSelecting { .. } => {}
            Gesture::Erasing { ids } => {
                let mut gone = Vec::new();
                // A frame's children go with it.
                let children = frame::erased_children(scene, &ids);
                for e in scene
                    .visible()
                    .filter(|e| ids.contains(e.id()) || children.contains(e.id()))
                {
                    gone.push(e.id().to_string());
                    // Labels go with what they label.
                    for b in e.bound_elements() {
                        if b.kind == "text" {
                            gone.push(b.id);
                        }
                    }
                }
                let mut changed: Vec<Element> = scene
                    .visible()
                    .filter(|e| gone.iter().any(|g| g == e.id()))
                    .map(|e| {
                        let mut d = e.clone();
                        d.set("isDeleted", json!(true));
                        d
                    })
                    .collect();
                // Arrows attached to what went let go of it.
                binding::update_arrows(scene, &mut changed);
                for mut d in changed {
                    bump(&mut d, rng);
                    out.changed.push(d);
                }
                out.done = !out.changed.is_empty();
            }
        }
        out
    }

    /// Ends a line or arrow made point by point (Escape, Enter, or clicking
    /// its last point again).
    pub(super) fn finish_linear(
        &mut self,
        scene: &Scene,
        id: &str,
        rng: &mut dyn Random,
    ) -> Output {
        let mut out = Output::default();
        self.gesture = None;
        let Some(e) = scene.element(id) else {
            return out;
        };
        let mut e = e.clone();
        let mut pts: Vec<Point> = e
            .points()
            .iter()
            .map(|[x, y]| [x + e.x(), y + e.y()])
            .collect();
        pts.dedup();
        if pts.len() < 2 {
            e.set("isDeleted", json!(true));
        } else {
            new::normalize_points(&mut e, &pts);
            self.selection = vec![id.to_string()];
            // An arrow's ends attach to the shapes they are on.
            if e.kind() == ElementType::Arrow {
                let (a, start) = binding::attach(&e, true, pts[0], scene, self.zoom);
                let (a, end) = binding::attach(&a, false, pts[pts.len() - 1], scene, self.zoom);
                let mut shapes: Vec<Element> = start.into_iter().collect();
                if let Some(end) = end {
                    match shapes.iter_mut().find(|s| s.id() == end.id()) {
                        // Both ends on one shape: one list with it.
                        Some(s) => *s = end,
                        None => shapes.push(end),
                    }
                }
                e = binding::follow(&a, scene, &shapes);
                for mut s in shapes {
                    bump(&mut s, rng);
                    out.changed.push(s);
                }
            }
        }
        bump(&mut e, rng);
        out.changed.push(e);
        out.done = true;
        if !self.tool_locked {
            self.tool = Tool::Selection;
            out.tool_changed = true;
        }
        out
    }

    /// Ends drawing a sticky note: sized as the click or drag made it, then
    /// its text is typed at once (unless the tool stays).
    fn finish_sticky_note(
        &mut self,
        scene: &Scene,
        e: &Element,
        origin: Point,
        rng: &mut dyn Random,
    ) -> Output {
        let font = (self.style.font_size, self.style.font_family);
        let mut note = crate::sticky::finish_drawn(e, origin, self.zoom, font);
        bump(&mut note, rng);
        let id = note.id().to_string();
        let mut out = Output {
            changed: vec![note.clone()],
            done: true,
            ..Output::default()
        };
        if self.tool_locked {
            self.selection.clear();
            return out;
        }
        self.tool = Tool::Selection;
        out.tool_changed = true;
        let mut s2 = scene.clone();
        if let Some(slot) = s2.elements.iter_mut().find(|x| x.id() == id) {
            *slot = note;
        }
        let label = self.edit_label(&s2, &id, rng);
        for c in label.changed {
            crate::sticky::upsert(&mut out.changed, c);
        }
        out.edit_text = label.edit_text;
        out
    }
}
