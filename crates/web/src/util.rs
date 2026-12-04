//! Small browser helpers: timers, time formatting, downloads, clipboard.

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use notekpr_core::paths;

pub fn window() -> web_sys::Window {
    web_sys::window().expect("no window")
}

pub fn document() -> web_sys::Document {
    window().document().expect("no document")
}

pub fn now_ms() -> i64 {
    js_sys::Date::now() as i64
}

/// Run `f` once after `ms` milliseconds.
pub fn set_timeout(ms: i32, f: impl FnOnce() + 'static) -> i32 {
    let cb = Closure::once_into_js(f);
    window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), ms)
        .unwrap_or(0)
}

pub fn clear_timeout(id: i32) {
    window().clear_timeout_with_handle(id);
}

/// Run `f` every `ms` milliseconds for the lifetime of the page. For a
/// shorter life, [`Interval`].
pub fn set_interval(ms: i32, f: impl FnMut() + 'static) {
    let cb = Closure::wrap(Box::new(f) as Box<dyn FnMut()>);
    let _ = window()
        .set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), ms);
    cb.forget();
}

/// Runs `f` every `ms` milliseconds until it is dropped.
pub struct Interval {
    id: i32,
    _cb: Closure<dyn FnMut()>,
}

impl Interval {
    pub fn new(ms: i32, f: impl FnMut() + 'static) -> Interval {
        let cb = Closure::wrap(Box::new(f) as Box<dyn FnMut()>);
        let id = window()
            .set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), ms)
            .unwrap_or(0);
        Interval { id, _cb: cb }
    }
}

impl Drop for Interval {
    // Cleared before the closure goes (fields drop after this).
    fn drop(&mut self) {
        window().clear_interval_with_handle(self.id);
    }
}

/// An event listener on `target`, removed when dropped. Dropping it from
/// inside its own call is fine: wasm-bindgen frees the closure once that
/// call returns.
pub struct Listener {
    target: web_sys::EventTarget,
    event: &'static str,
    cb: Closure<dyn FnMut(web_sys::Event)>,
}

impl Listener {
    pub fn new(
        target: &web_sys::EventTarget,
        event: &'static str,
        f: impl FnMut(web_sys::Event) + 'static,
    ) -> Listener {
        let cb = Closure::wrap(Box::new(f) as Box<dyn FnMut(web_sys::Event)>);
        let _ = target.add_event_listener_with_callback(event, cb.as_ref().unchecked_ref());
        Listener {
            target: target.clone(),
            event,
            cb,
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self
            .target
            .remove_event_listener_with_callback(self.event, self.cb.as_ref().unchecked_ref());
    }
}

/// Run `work` holding the Web Lock `name` (exclusive, across this
/// browser's tabs of the app): the others wait their turn. Without Web
/// Locks (old browsers): `None`, not run — what needs the lock can't be
/// done safely.
pub async fn with_lock<T: 'static>(
    name: &str,
    work: impl std::future::Future<Output = T> + 'static,
) -> Option<T> {
    let locks = js_sys::Reflect::get(&window().navigator(), &"locks".into())
        .ok()
        .filter(|l| l.is_object());
    let request = locks.as_ref().and_then(|l| {
        js_sys::Reflect::get(l, &"request".into())
            .ok()?
            .dyn_into::<js_sys::Function>()
            .ok()
    });
    let (Some(locks), Some(request)) = (locks, request) else {
        return None;
    };
    // Granted: `granted` resolves; held until `release` resolves the
    // promise the lock waits on.
    let mut slots = None;
    let granted = js_sys::Promise::new(&mut |res, _| slots = Some(res));
    let on_grant = slots.expect("the executor runs synchronously");
    let mut held = None;
    let hold = js_sys::Promise::new(&mut |res, _| held = Some(res));
    let release = held.expect("the executor runs synchronously");
    let callback = Closure::once_into_js(move |_lock: JsValue| -> JsValue {
        let _ = on_grant.call0(&JsValue::NULL);
        hold.into()
    });
    if request
        .call2(&locks, &JsValue::from_str(name), &callback)
        .is_err()
    {
        return None;
    }
    let _ = wasm_bindgen_futures::JsFuture::from(granted).await;
    let out = work.await;
    let _ = release.call0(&JsValue::NULL);
    Some(out)
}

pub async fn sleep(ms: i32) {
    let p = js_sys::Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = wasm_bindgen_futures::JsFuture::from(p).await;
}

/// A trailing-edge debouncer for UI work.
#[derive(Clone, Default)]
pub struct Debounce(Rc<RefCell<Option<i32>>>);

impl Debounce {
    pub fn run(&self, ms: i32, f: impl FnOnce() + 'static) {
        if let Some(id) = self.0.borrow_mut().take() {
            clear_timeout(id);
        }
        let slot = self.0.clone();
        let id = set_timeout(ms, move || {
            slot.borrow_mut().take();
            f();
        });
        *self.0.borrow_mut() = Some(id);
    }
}

/// Runs work at most once per interval: the first call schedules it, the
/// calls until it runs join that run. Unlike [`Debounce`], a steady stream of
/// calls doesn't hold it back.
#[derive(Clone, Default)]
pub struct Throttle(Rc<std::cell::Cell<bool>>);

impl Throttle {
    pub fn run(&self, ms: i32, f: impl FnOnce() + 'static) {
        if self.0.replace(true) {
            return;
        }
        let scheduled = self.0.clone();
        set_timeout(ms, move || {
            scheduled.set(false);
            f();
        });
    }
}

pub fn relative_time(ms: i64) -> String {
    let diff = (now_ms() - ms).max(0) / 1000;
    match diff {
        0..=44 => "just now".into(),
        45..=89 => "a minute ago".into(),
        90..=3599 => format!("{} minutes ago", diff / 60),
        3600..=7199 => "an hour ago".into(),
        7200..=86_399 => format!("{} hours ago", diff / 3600),
        86_400..=172_799 => "yesterday".into(),
        _ => absolute_time(ms),
    }
}

pub fn absolute_time(ms: i64) -> String {
    let d = js_sys::Date::new(&JsValue::from_f64(ms as f64));
    let s: String = d.to_locale_string("default", &JsValue::UNDEFINED).into();
    s
}

/// The local date, without the time.
pub fn date(ms: i64) -> String {
    let d = js_sys::Date::new(&JsValue::from_f64(ms as f64));
    d.to_locale_date_string("default", &JsValue::UNDEFINED)
        .into()
}

/// The local time of day, "15:04".
pub fn clock_time(ms: i64) -> String {
    let d = js_sys::Date::new(&JsValue::from_f64(ms as f64));
    format!("{:02}:{:02}", d.get_hours(), d.get_minutes())
}

/// When a time to come is, in words: "about 15:04" today, "tomorrow at
/// about 15:04", else its date too.
pub fn about_when(ms: i64) -> String {
    let day = |ms: i64| date(ms);
    let at = clock_time(ms);
    if day(ms) == day(now_ms()) {
        format!("about {at}")
    } else if day(ms) == day(now_ms() + 86_400_000) {
        format!("tomorrow at about {at}")
    } else {
        format!("{} at about {at}", date(ms))
    }
}

/// "1 note", "3 notes".
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "a", "a and b", "a, b and c".
pub fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// Offer bytes to the user as a file download.
pub fn download(name: &str, mime: &str, data: &[u8]) {
    let arr = js_sys::Uint8Array::from(data);
    let parts = js_sys::Array::new();
    parts.push(&arr.buffer());
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type(mime);
    let Ok(blob) = web_sys::Blob::new_with_buffer_source_sequence_and_options(&parts, &opts) else {
        return;
    };
    let Ok(url) = web_sys::Url::create_object_url_with_blob(&blob) else {
        return;
    };
    let a: web_sys::HtmlAnchorElement = document().create_element("a").unwrap().unchecked_into();
    a.set_href(&url);
    a.set_download(name);
    a.click();
    set_timeout(1000, move || {
        let _ = web_sys::Url::revoke_object_url(&url);
    });
}

pub fn blob_url(data: &[u8], mime: &str) -> Option<String> {
    let arr = js_sys::Uint8Array::from(data);
    let parts = js_sys::Array::new();
    parts.push(&arr.buffer());
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type(mime);
    let blob = web_sys::Blob::new_with_buffer_source_sequence_and_options(&parts, &opts).ok()?;
    web_sys::Url::create_object_url_with_blob(&blob).ok()
}

pub fn copy_to_clipboard(text: &str) {
    let nav = window().navigator();
    let _ = nav.clipboard().write_text(text);
}

/// Puts a PNG picture on the clipboard (`ClipboardItem`); whether the
/// browser took it.
pub fn copy_png_to_clipboard(png: &[u8]) -> bool {
    let arr = js_sys::Uint8Array::from(png);
    let parts = js_sys::Array::of1(&arr.buffer());
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type("image/png");
    let Ok(blob) = web_sys::Blob::new_with_buffer_source_sequence_and_options(&parts, &opts) else {
        return false;
    };
    let record = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&record, &"image/png".into(), &blob);
    let Ok(ctor) = js_sys::Reflect::get(&window(), &"ClipboardItem".into()) else {
        return false;
    };
    let ctor: &js_sys::Function = ctor.unchecked_ref();
    let Ok(item) = js_sys::Reflect::construct(ctor, &js_sys::Array::of1(&record)) else {
        return false;
    };
    let clipboard = window().navigator().clipboard();
    let Ok(write) = js_sys::Reflect::get(&clipboard, &"write".into()) else {
        return false;
    };
    let write: &js_sys::Function = write.unchecked_ref();
    write.call1(&clipboard, &js_sys::Array::of1(&item)).is_ok()
}

pub async fn read_file(file: &web_sys::File) -> Option<Vec<u8>> {
    let buf = wasm_bindgen_futures::JsFuture::from(file.array_buffer())
        .await
        .ok()?;
    Some(js_sys::Uint8Array::new(&buf).to_vec())
}

/// Guess a MIME type from a file name (only used for display and blob URLs).
pub fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "pdf" => "application/pdf",
        "md" => "text/markdown",
        "txt" => "text/plain",
        "json" => "application/json",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

pub fn is_image(name: &str) -> bool {
    mime_for(name).starts_with("image/") && !name.to_ascii_lowercase().ends_with(".svg")
}

/// Whether a file shows in the note it is added to (a picture, a player):
/// linked as `![[name]]`, not `[[name]]`.
pub fn shows_in_note(name: &str) -> bool {
    is_image(name) || paths::media(name).is_some()
}

/// Whether an attachment may be opened in a browser tab: raster images,
/// PDFs, videos and audio only (a video or audio opens in the browser's
/// player, which runs no scripts). A `blob:` URL belongs to this app's
/// origin, so anything that can carry scripts (SVG, HTML, …) would run as
/// the app; those are downloaded instead.
pub fn opens_inline(name: &str) -> bool {
    shows_in_note(name) || mime_for(name) == "application/pdf"
}

/// Stable, pleasant colour for a user id (presence cursors, avatars).
pub fn user_color(id: &str) -> String {
    const COLORS: [&str; 10] = [
        "#e5484d", "#f76b15", "#ffc53d", "#46a758", "#12a594", "#0090ff", "#3e63dd", "#8e4ec6",
        "#d6409f", "#978365",
    ];
    let h = id
        .bytes()
        .fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    COLORS[(h as usize) % COLORS.len()].to_string()
}

pub fn initials(name: &str) -> String {
    let mut parts = name.split_whitespace();
    let a = parts.next().and_then(|p| p.chars().next());
    let b = parts.next().and_then(|p| p.chars().next());
    match (a, b) {
        (Some(a), Some(b)) => format!("{a}{b}").to_uppercase(),
        (Some(a), None) => a.to_uppercase().collect(),
        _ => "?".into(),
    }
}

pub fn is_mac() -> bool {
    window()
        .navigator()
        .platform()
        .map(|p| p.to_lowercase().contains("mac"))
        .unwrap_or(false)
}

pub fn mod_key() -> &'static str {
    if is_mac() { "⌘" } else { "Ctrl" }
}

/// Touch-first devices (don't pop up the keyboard unasked).
pub fn is_touch() -> bool {
    window()
        .match_media("(pointer: coarse)")
        .ok()
        .flatten()
        .is_some_and(|m| m.matches())
}

/// A phone-sized window: the layout of `@media (max-width: 760px)` in
/// style.css (the sidebar and the side panel cover the page).
pub fn is_phone() -> bool {
    window()
        .match_media("(max-width: 760px)")
        .ok()
        .flatten()
        .is_some_and(|m| m.matches())
}

/// Set a CSS variable on the page's root element (`:root` in style.css).
pub fn set_root_var(name: &str, value: &str) {
    if let Some(root) = document()
        .document_element()
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = root.style().set_property(name, value);
    }
}

pub fn log(msg: &str) {
    web_sys::console::log_1(&JsValue::from_str(msg));
}

pub fn warn(msg: &str) {
    web_sys::console::warn_1(&JsValue::from_str(msg));
}

/// An image file, decoded (for [`encode_square`]); `None` if the browser
/// can't read it as an image.
pub async fn load_image(file: &web_sys::Blob) -> Option<web_sys::HtmlImageElement> {
    let url = web_sys::Url::create_object_url_with_blob(file).ok()?;
    let img = web_sys::HtmlImageElement::new().ok()?;
    img.set_src(&url);
    let decoded = wasm_bindgen_futures::JsFuture::from(img.decode())
        .await
        .is_ok();
    let _ = web_sys::Url::revoke_object_url(&url);
    (decoded && img.natural_width() > 0 && img.natural_height() > 0).then_some(img)
}

/// An image file to make a picture from, `side` pixels across its shorter
/// side or fewer: an SVG redrawn at that size ([`sized_svg`]), any other as
/// it is (a small one isn't blown up).
pub async fn load_picture_source(
    file: &web_sys::File,
    side: u32,
) -> Option<web_sys::HtmlImageElement> {
    let svg = file.type_() == "image/svg+xml" || file.name().to_ascii_lowercase().ends_with(".svg");
    if svg
        && let Some(sized) = read_file(file)
            .await
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|t| sized_svg(&t, side))
    {
        let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(sized.as_bytes()).buffer());
        let opts = web_sys::BlobPropertyBag::new();
        opts.set_type("image/svg+xml");
        let blob =
            web_sys::Blob::new_with_buffer_source_sequence_and_options(&parts, &opts).ok()?;
        return load_image(&blob).await;
    }
    load_image(file).await
}

/// `svg` with its root element `side` pixels across its shorter side, in
/// its own proportions (its `viewBox`, else its width and height), and a
/// `viewBox` so that the drawing scales with it. SVG files size themselves
/// loosely (24 pixels, `1em`, or not at all, which browsers draw small or
/// not at all into a picture); being drawings, they can be any size. `None`
/// if it has no `<svg>` element.
pub fn sized_svg(svg: &str, side: u32) -> Option<String> {
    // The root element's start tag: after the prolog, comments and doctype.
    let mut start = 0;
    loop {
        start += svg[start..].find('<')?;
        let rest = &svg[start..];
        let skip = if rest.starts_with("<!--") {
            rest.find("-->")? + 3
        } else if rest.starts_with("<?") {
            rest.find("?>")? + 2
        } else if rest.starts_with("<!") {
            rest.find('>')? + 1
        } else {
            break;
        };
        start += skip;
    }
    let is_svg = svg[start..]
        .strip_prefix("<svg")
        .and_then(|r| r.chars().next())
        .is_some_and(|c| c.is_whitespace() || c == '>' || c == '/');
    if !is_svg {
        return None;
    }
    let mut quote = None;
    let end = start
        + svg[start..]
            .char_indices()
            .find_map(|(i, c)| match (quote, c) {
                (None, '"' | '\'') => {
                    quote = Some(c);
                    None
                }
                (Some(q), c) if c == q => {
                    quote = None;
                    None
                }
                (None, '>') => Some(i),
                _ => None,
            })?;
    let inner = svg[start + 4..end].trim_end();
    let (inner, closed) = match inner.strip_suffix('/') {
        Some(i) => (i, "/>"),
        None => (inner, ">"),
    };
    // Its attributes, as written.
    let mut attrs: Vec<(&str, &str)> = vec![];
    let mut rest = inner;
    loop {
        rest = rest.trim_start();
        let Some(eq) = rest.find('=') else { break };
        let name = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let q = after.chars().next()?;
        if q != '"' && q != '\'' {
            return None;
        }
        let close = after[1..].find(q)?;
        attrs.push((name, &after[1..1 + close]));
        rest = &after[close + 2..];
    }
    let get = |n: &str| attrs.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
    let px = |v: &str| -> Option<f64> {
        let v = v.trim();
        let n: f64 = v.strip_suffix("px").unwrap_or(v).trim().parse().ok()?;
        (n > 0.0).then_some(n)
    };
    let view_box = get("viewBox").and_then(|v| {
        let n: Vec<f64> = v
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().ok())
            .collect::<Option<_>>()?;
        (n.len() == 4 && n[2] > 0.0 && n[3] > 0.0).then(|| (n[2], n[3]))
    });
    let own = get("width").and_then(px).zip(get("height").and_then(px));
    let (w, h) = view_box.or(own).unwrap_or((1.0, 1.0));
    let scale = f64::from(side) / w.min(h);
    let mut tag = String::from("<svg");
    for (k, v) in &attrs {
        if *k != "width" && *k != "height" {
            tag.push_str(&format!(" {k}=\"{v}\""));
        }
    }
    if view_box.is_none()
        && let Some((w, h)) = own
    {
        tag.push_str(&format!(" viewBox=\"0 0 {w} {h}\""));
    }
    tag.push_str(&format!(
        " width=\"{}\" height=\"{}\"{closed}",
        (w * scale).round(),
        (h * scale).round()
    ));
    Some(format!("{}{tag}{}", &svg[..start], &svg[end + 1..]))
}

/// The middle square of `img`, `side` pixels wide, encoded as `mime`
/// (`quality` 0–1 for lossy types; `opaque` puts it on white, for types
/// without transparency): `(type, bytes)`. Browsers that can't encode
/// `mime` use PNG, so check the type.
pub fn encode_square(
    img: &web_sys::HtmlImageElement,
    side: u32,
    mime: &str,
    quality: f64,
    opaque: bool,
) -> Option<(String, Vec<u8>)> {
    let (w, h) = (img.natural_width() as f64, img.natural_height() as f64);
    let s = w.min(h);
    let canvas: web_sys::HtmlCanvasElement =
        document().create_element("canvas").ok()?.dyn_into().ok()?;
    canvas.set_width(side);
    canvas.set_height(side);
    let ctx: web_sys::CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
    let side = side as f64;
    if opaque {
        ctx.set_fill_style_str("#ffffff");
        ctx.fill_rect(0.0, 0.0, side, side);
    }
    ctx.draw_image_with_html_image_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
        img,
        (w - s) / 2.0,
        (h - s) / 2.0,
        s,
        s,
        0.0,
        0.0,
        side,
        side,
    )
    .ok()?;
    let url = canvas
        .to_data_url_with_type_and_encoder_options(mime, &JsValue::from_f64(quality))
        .ok()?;
    let (ty, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    Some((ty.to_string(), notekpr_core::b64::decode(data).ok()?))
}

/// `s` with its first letter in upper case ("this browser" → "This browser").
pub fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svgs_are_drawn_at_the_size_wanted() {
        let at = |svg: &str| sized_svg(svg, 64).unwrap();
        // Its own size, any unit or none: the viewBox's proportions.
        assert_eq!(
            at(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path d="M1 1"/></svg>"#
            ),
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="64" height="64"><path d="M1 1"/></svg>"#
        );
        assert!(
            at(r#"<svg width="1em" height="1em" viewBox="0 0 24 24"></svg>"#)
                .contains(r#"width="64" height="64""#)
        );
        assert!(
            at(r#"<svg viewBox="0,0,48,24"/>"#)
                .ends_with(r#"viewBox="0,0,48,24" width="128" height="64"/>"#)
        );
        // Without a viewBox: one from its own size, so that it scales.
        assert_eq!(
            at(r#"<svg width="32px" height='16'><g/></svg>"#),
            r#"<svg viewBox="0 0 32 16" width="128" height="64"><g/></svg>"#
        );
        // Neither: a square.
        assert!(at("<svg><g/></svg>").starts_with(r#"<svg width="64" height="64">"#));
        // After a prolog and a comment; a quoted ">" isn't the tag's end.
        let s = at(
            "<?xml version=\"1.0\"?>\n<!-- <svg> -->\n<svg data-x=\"a>b\" viewBox=\"0 0 10 10\">x</svg>",
        );
        assert!(
            s.ends_with(
                "<svg data-x=\"a>b\" viewBox=\"0 0 10 10\" width=\"64\" height=\"64\">x</svg>"
            ),
            "{s}"
        );
        assert_eq!(sized_svg("<svgx/>", 64), None);
        assert_eq!(sized_svg("not an svg", 64), None);
        assert_eq!(
            sized_svg("<html><svg></svg></html>", 64),
            None,
            "not an SVG file"
        );
    }

    #[test]
    fn only_raster_images_pdfs_and_media_open_inline() {
        for ok in [
            "a.png",
            "b.JPG",
            "c.jpeg",
            "d.gif",
            "e.webp",
            "f.avif",
            "g.pdf",
            "dir/h.PDF",
            "i.mp4",
            "j.webm",
            "k.MOV",
            "l.mp3",
            "m.m4a",
        ] {
            assert!(opens_inline(ok), "{ok}");
        }
        for bad in [
            "a.svg", "b.SVG", "c.html", "d.htm", "e.xhtml", "f.xml", "g.md", "h", "i.js",
        ] {
            assert!(!opens_inline(bad), "{bad}");
        }
    }

    #[test]
    fn media_have_their_types() {
        for name in [
            "a.mp4", "b.m4v", "c.webm", "d.ogv", "e.mov", "f.mkv", "g.mp3", "h.m4a", "i.aac",
            "j.wav", "k.ogg", "l.oga", "m.opus", "n.flac",
        ] {
            let want = match paths::media(name) {
                Some(paths::Media::Video) => "video/",
                Some(paths::Media::Audio) => "audio/",
                None => panic!("{name} plays"),
            };
            assert!(mime_for(name).starts_with(want), "{name}");
        }
    }
}
