//! Lightweight Markdown analysis for knowledge navigation: internal links
//! (wiki-style `[[...]]` and relative Markdown links), tags, headings and
//! frontmatter. Runs on trusted clients only, since the server never sees plaintext.

use std::collections::HashMap;

use crate::paths;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Wiki,
    Markdown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub kind: LinkKind,
    /// Target as written, without heading/alias (e.g. `Folder/Note`).
    pub target: String,
    pub heading: Option<String>,
    pub alias: Option<String>,
    /// `![[...]]` / `![](...)`.
    pub embed: bool,
    /// Byte range of the whole link in the source.
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    pub offset: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteInfo {
    pub links: Vec<Link>,
    pub tags: Vec<String>,
    pub headings: Vec<Heading>,
    /// Raw frontmatter body (between the `---` fences), if present.
    pub frontmatter: Option<String>,
}

pub(crate) fn is_fence(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with("```") {
        Some("```")
    } else if t.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}

/// Byte length of the leading frontmatter block (including fences), if any.
pub fn frontmatter_len(text: &str) -> Option<usize> {
    let first = text.lines().next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let mut off = first.len() + 1;
    for line in text[off.min(text.len())..].split_inclusive('\n') {
        if line.trim_end() == "---" || line.trim_end() == "..." {
            return Some((off + line.len()).min(text.len()));
        }
        off += line.len();
    }
    None
}

pub fn analyze(text: &str) -> NoteInfo {
    analyze_with(text, false)
}

/// [`analyze`], also reading lines indented as code (`indented`): in a
/// nested list they are the list's (what a public copy rewrites,
/// `crate::public`, misses nothing that way).
pub(crate) fn analyze_with(text: &str, indented: bool) -> NoteInfo {
    let mut info = NoteInfo::default();
    let mut body_start = 0;
    if let Some(len) = frontmatter_len(text) {
        let first_nl = text.find('\n').map(|i| i + 1).unwrap_or(len);
        let inner = &text[first_nl..len];
        let inner = inner.trim_end_matches(['\n', '\r']);
        let inner = inner
            .strip_suffix("---")
            .or_else(|| inner.strip_suffix("..."))
            .unwrap_or(inner);
        info.frontmatter = Some(inner.to_string());
        info.tags.extend(frontmatter_tags(inner));
        body_start = len;
    }
    let mut fence: Option<&str> = None;
    let mut offset = body_start;
    for raw in text[body_start..].split_inclusive('\n') {
        let line = raw.trim_end_matches(['\n', '\r']);
        let line_off = offset;
        offset += raw.len();
        if let Some(f) = fence {
            if line.trim_start().starts_with(f) {
                fence = None;
            }
            continue;
        }
        if let Some(f) = is_fence(line) {
            fence = Some(f);
            continue;
        }
        if !indented && (line.starts_with("    ") || line.starts_with('\t')) {
            // Indented code block (approximation: only outside lists matters rarely).
            continue;
        }
        if let Some(h) = heading(line) {
            info.headings.push(Heading {
                level: h.0,
                text: without_html(h.1).trim().to_string(),
                offset: line_off,
            });
        }
        let masked = mask_html(&mask_inline_code(line));
        scan_links(&masked, line, line_off, &mut info.links);
        scan_tags(&masked, line, &mut info.tags);
    }
    let mut seen = std::collections::HashSet::new();
    info.tags.retain(|t| seen.insert(t.to_lowercase()));
    info
}

/// `text` as a reader sees it, for search: without raw HTML tags (a colored
/// word is `<span style="color: …">word</span>`), except in code, where they
/// are text.
pub fn shown_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<&str> = None;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\n', '\r']);
        if let Some(f) = fence {
            if line.trim_start().starts_with(f) {
                fence = None;
            }
            out.push_str(raw);
            continue;
        }
        if let Some(f) = is_fence(line) {
            fence = Some(f);
        }
        if fence.is_some() || line.starts_with("    ") || line.starts_with('\t') {
            out.push_str(raw);
            continue;
        }
        let mut last = 0;
        for (a, b) in html_ranges(&mask_inline_code(line)) {
            out.push_str(&raw[last..a]);
            last = b;
        }
        out.push_str(&raw[last..]);
    }
    out
}

/// `(level, text)` for ATX headings.
pub fn heading(line: &str) -> Option<(u8, &str)> {
    let t = line.trim_start_matches(' ');
    if line.len() - t.len() > 3 {
        return None;
    }
    let hashes = t.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &t[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    Some((hashes as u8, rest.trim().trim_end_matches('#').trim_end()))
}

/// Replace inline code spans with spaces so links/tags inside them are ignored,
/// keeping byte offsets intact.
pub(crate) fn mask_inline_code(line: &str) -> String {
    let b = line.as_bytes();
    let mut out = line.as_bytes().to_vec();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'`' {
            let ticks = b[i..].iter().take_while(|c| **c == b'`').count();
            let open_end = i + ticks;
            // find closing run of equal length
            let mut j = open_end;
            let mut closed = None;
            while j < b.len() {
                if b[j] == b'`' {
                    let run = b[j..].iter().take_while(|c| **c == b'`').count();
                    if run == ticks {
                        closed = Some(j + run);
                        break;
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            if let Some(end) = closed {
                // Blank out the whole span (any byte), preserving offsets.
                out[i..end].fill(b' ');
                i = end;
                continue;
            }
            i = open_end;
            continue;
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| line.to_string())
}

/// The length of the raw HTML at the start of `s` as CommonMark sees it in
/// a line (§6.6): an open tag, a closing tag or a comment (`<!-- … -->`).
pub fn html_tag_len(s: &[u8]) -> Option<usize> {
    if s.first() != Some(&b'<') {
        return None;
    }
    if s.starts_with(b"<!--") {
        // `<!-->` and `<!--->` are comments too.
        return find(&s[2..], b"-->").map(|i| 2 + i + 3);
    }
    if s.get(1) == Some(&b'/') {
        let n = html_tag_name(&s[2..]);
        if n == 0 {
            return None;
        }
        let i = 2 + n;
        let i = i + spaces(&s[i..]);
        return (s.get(i) == Some(&b'>')).then_some(i + 1);
    }
    let n = html_tag_name(&s[1..]);
    if n == 0 {
        return None;
    }
    let mut i = 1 + n;
    // Attributes: whitespace, a name, maybe `=` and a value.
    loop {
        let ws = spaces(&s[i..]);
        let a = i + ws;
        let name_start = s
            .get(a)
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b':'));
        if ws == 0 || !name_start {
            break;
        }
        let mut j = a
            + 1
            + s[a + 1..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
                .count();
        let k = j + spaces(&s[j..]);
        if s.get(k) == Some(&b'=') {
            let v = k + 1 + spaces(&s[k + 1..]);
            match s.get(v) {
                Some(q @ (b'"' | b'\'')) => {
                    let close = s[v + 1..].iter().position(|b| b == q)?;
                    j = v + 1 + close + 1;
                }
                Some(_) => {
                    let len = s[v..]
                        .iter()
                        .take_while(|b| {
                            !matches!(
                                b,
                                b' ' | b'\t' | b'\n' | b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'
                            )
                        })
                        .count();
                    if len == 0 {
                        return None;
                    }
                    j = v + len;
                }
                None => return None,
            }
        }
        i = j;
    }
    i += spaces(&s[i..]);
    if s.get(i) == Some(&b'/') {
        i += 1;
    }
    (s.get(i) == Some(&b'>')).then_some(i + 1)
}

/// The ASCII tag name at the start of `s` (a letter, then letters, digits
/// and `-`), as its length.
pub fn html_tag_name(s: &[u8]) -> usize {
    if !s.first().is_some_and(u8::is_ascii_alphabetic) {
        return 0;
    }
    1 + s[1..]
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
        .count()
}

fn spaces(s: &[u8]) -> usize {
    s.iter().take_while(|b| matches!(b, b' ' | b'\t')).count()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Where the raw HTML (tags and comments) in `line` is.
pub(crate) fn html_ranges(line: &str) -> Vec<(usize, usize)> {
    let b = line.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<'
            && (i == 0 || b[i - 1] != b'\\')
            && let Some(len) = html_tag_len(&b[i..])
        {
            out.push((i, i + len));
            i += len;
        } else {
            i += 1;
        }
    }
    out
}

/// Replace raw HTML with spaces, keeping byte offsets: a `#` in
/// `style="color: #e44045"` isn't a tag, nor `[[x]]` in an attribute a link.
pub(crate) fn mask_html(line: &str) -> String {
    let mut out = line.as_bytes().to_vec();
    for (a, b) in html_ranges(line) {
        out[a..b].fill(b' ');
    }
    String::from_utf8(out).unwrap_or_else(|_| line.to_string())
}

/// `s` without raw HTML (a heading's text without its `<span …>`).
fn without_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for (a, b) in html_ranges(s) {
        out.push_str(&s[last..a]);
        last = b;
    }
    out.push_str(&s[last..]);
    out
}

fn scan_links(masked: &str, orig: &str, line_off: usize, out: &mut Vec<Link>) {
    let b = masked.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'['
            && b.get(i + 1) == Some(&b'[')
            && let Some(close) = masked[i + 2..].find("]]")
        {
            let inner = &orig[i + 2..i + 2 + close];
            if !inner.is_empty() && !inner.contains('\n') && !inner.contains('[') {
                let embed = i > 0 && b[i - 1] == b'!';
                let (target_part, alias) = match inner.split_once('|') {
                    Some((t, a)) => (t, Some(a.trim().to_string())),
                    None => (inner, None),
                };
                let (target, heading) = match target_part.split_once('#') {
                    Some((t, h)) => (t.trim().to_string(), Some(h.trim().to_string())),
                    None => (target_part.trim().to_string(), None),
                };
                let start = if embed { i - 1 } else { i };
                out.push(Link {
                    kind: LinkKind::Wiki,
                    target,
                    heading,
                    alias,
                    embed,
                    start: line_off + start,
                    end: line_off + i + 2 + close + 2,
                });
                i = i + 2 + close + 2;
                continue;
            }
        }
        if b[i] == b']' && b.get(i + 1) == Some(&b'(') {
            // Find matching '[' backwards on this line.
            if let Some(open) = masked[..i].rfind('[')
                && let Some((dest, close_rel)) = destination(&masked.as_bytes()[i + 2..])
            {
                let raw_target = unescape(&orig[i + 2 + dest.start..i + 2 + dest.end]);
                let raw_target = raw_target.as_str();
                if is_internal_target(raw_target) {
                    let embed = open > 0 && b[open - 1] == b'!';
                    let decoded = percent_decode(raw_target);
                    let (target, heading) = match decoded.split_once('#') {
                        Some((t, h)) => (t.to_string(), Some(h.to_string())),
                        None => (decoded, None),
                    };
                    if !target.is_empty() {
                        out.push(Link {
                            kind: LinkKind::Markdown,
                            target,
                            heading,
                            alias: Some(orig[open + 1..i].to_string()),
                            embed,
                            start: line_off + if embed { open - 1 } else { open },
                            end: line_off + i + 2 + close_rel + 1,
                        });
                    }
                }
                i = i + 2 + close_rel + 1;
                continue;
            }
        }
        i += 1;
    }
}

/// In what follows a link's `](`: where its destination is (without its
/// `<…>`) and where the `)` closing the link is. As CommonMark reads it: a
/// destination holds balanced and escaped parentheses (`a(b)c`, `a\(b`),
/// or anything but `>` in `<…>`; a title in quotes or parentheses may
/// follow it.
fn destination(b: &[u8]) -> Option<(std::ops::Range<usize>, usize)> {
    let spaces = |mut j: usize| {
        while j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        j
    };
    let mut j = spaces(0);
    let dest = if b.get(j) == Some(&b'<') {
        let start = j + 1;
        j = start;
        while j < b.len() && b[j] != b'>' {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        if j >= b.len() {
            return None;
        }
        j += 1;
        start..j - 1
    } else {
        let start = j;
        let mut depth = 0usize;
        while j < b.len() {
            match b[j] {
                b'\\' => {
                    j += 2;
                    continue;
                }
                b'(' => depth += 1,
                b')' if depth == 0 => break,
                b')' => depth -= 1,
                b' ' | b'\t' => break,
                _ => {}
            }
            j += 1;
        }
        start..j.min(b.len())
    };
    j = spaces(j);
    match *b.get(j)? {
        b')' => Some((dest, j)),
        q @ (b'"' | b'\'' | b'(') => {
            let close = if q == b'(' { b')' } else { q };
            j += 1;
            while j < b.len() && b[j] != close {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            j = spaces(j + 1);
            (b.get(j) == Some(&b')')).then_some((dest, j))
        }
        _ => None,
    }
}

/// A destination as written, its backslash escapes undone (`a\(b` is `a(b`).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&n) = chars.peek()
            && n.is_ascii_punctuation()
        {
            out.push(n);
            chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether a Markdown link target refers to another file in the vault.
pub fn is_internal_target(t: &str) -> bool {
    if t.is_empty() || t.starts_with('#') || t.starts_with("//") {
        return false;
    }
    // Any URI scheme ("https:", "mailto:", "javascript:") is external.
    if let Some(colon) = t.find(':') {
        let scheme = &t[..colon];
        if !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        {
            return false;
        }
    }
    true
}

pub fn percent_decode(s: &str) -> String {
    fn hex(c: u8) -> Option<u8> {
        (c as char).to_digit(16).map(|d| d as u8)
    }
    // Works on bytes: `%` may be followed by anything, including the middle
    // of a multibyte character.
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                b.get(i + 1).and_then(|c| hex(*c)),
                b.get(i + 2).and_then(|c| hex(*c)),
            )
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn is_tag_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-' || c == '/'
}

/// The tag right after a `#` that follows `prev` (`None`: the text starts
/// there), at the start of `rest`: its name's length. A tag starts at the
/// start, after a space, `(` or `,` — not inside a word or a link — and is
/// letters, digits, `_`, `-` and `/` (`#garden/tomatoes`), without a `/` at
/// its end, and not only digits (`#123`). The one rule for the index, the
/// editor and the reading view.
pub fn tag_after_hash(prev: Option<char>, rest: &str) -> Option<usize> {
    if !prev.is_none_or(|p| p.is_whitespace() || p == '(' || p == ',') {
        return None;
    }
    let len: usize = rest
        .chars()
        .take_while(|c| is_tag_char(*c))
        .map(char::len_utf8)
        .sum();
    let tag = rest[..len].trim_end_matches('/');
    (!tag.is_empty() && !tag.chars().all(|c| c.is_ascii_digit())).then_some(tag.len())
}

fn scan_tags(masked: &str, orig: &str, out: &mut Vec<String>) {
    // Heading markers aren't tags (a `#` before a space or another `#`
    // names none), but tags inside heading text are.
    let chars: Vec<(usize, char)> = masked.char_indices().collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        if c != '#' {
            continue;
        }
        let rest = &orig[i + 1..];
        if let Some(len) = tag_after_hash((k > 0).then(|| chars[k - 1].1), rest) {
            out.push(rest[..len].to_string());
        }
    }
}

fn frontmatter_tags(fm: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut in_list = false;
    for line in fm.lines() {
        let t = line.trim();
        if in_list {
            if let Some(item) = t.strip_prefix("- ") {
                tags.push(clean_tag(item));
                continue;
            }
            if t.is_empty() {
                continue;
            }
            in_list = false;
        }
        let Some(rest) = t.strip_prefix("tags:").or_else(|| t.strip_prefix("tag:")) else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            in_list = true;
        } else {
            let rest = rest.trim_start_matches('[').trim_end_matches(']');
            tags.extend(
                rest.split([',', ' '])
                    .filter(|s| !s.trim().is_empty())
                    .map(clean_tag),
            );
        }
    }
    tags.retain(|t| !t.is_empty());
    tags
}

fn clean_tag(s: &str) -> String {
    s.trim()
        .trim_matches(['"', '\''])
        .trim_start_matches('#')
        .to_string()
}

/// Normalised key for link resolution: lower-case, without `.md`.
fn link_key(s: &str) -> String {
    let s = s.trim().trim_start_matches("./").trim_start_matches('/');
    let s = if paths::is_note(s) {
        &s[..s.len() - 3]
    } else {
        s
    };
    s.to_lowercase()
}

/// Resolve a link from the note at `from_path` to one of `candidates`
/// (`(id, path)` pairs). Wiki links resolve like Obsidian: exact path first,
/// then by file name with the shortest path winning. Markdown links are
/// resolved relative to the linking note's folder first. For more than a
/// link or two, a [`Resolver`] resolves the same way at a fraction of the cost.
pub fn resolve<'a>(
    link: &Link,
    from_path: &str,
    candidates: &'a [(String, String)],
) -> Option<&'a str> {
    if link.target.is_empty() {
        // `[[#Heading]]` refers to the current note.
        return candidates
            .iter()
            .find(|(_, p)| p == from_path)
            .map(|(id, _)| id.as_str());
    }
    if link.kind == LinkKind::Markdown {
        let folder = paths::parent(from_path);
        let joined = join_relative(folder, &link.target);
        if let Some(joined) = joined {
            let key = link_key(&joined);
            if let Some((id, _)) = candidates.iter().find(|(_, p)| link_key(p) == key) {
                return Some(id);
            }
        }
    }
    let key = link_key(&link.target);
    if let Some((id, _)) = candidates.iter().find(|(_, p)| link_key(p) == key) {
        return Some(id);
    }
    let mut best: Option<&(String, String)> = None;
    for c in candidates {
        let k = link_key(&c.1);
        if k.ends_with(&format!("/{key}")) {
            best = match best {
                Some(b) if b.1.len() < c.1.len() || (b.1.len() == c.1.len() && b.1 <= c.1) => {
                    Some(b)
                }
                _ => Some(c),
            };
        }
    }
    best.map(|(id, _)| id.as_str())
}

/// [`resolve`] for many links against the same candidates. Each path's key,
/// and every tail of it after a `/`, is worked out once, so a link costs a
/// few lookups instead of a pass over every candidate (a vault's thousands
/// of links times its thousands of notes, otherwise). Resolves exactly as
/// [`resolve`] does.
#[derive(Clone, Debug)]
pub struct Resolver {
    candidates: Vec<(String, String)>,
    /// Path → the first candidate with it (`[[#Heading]]`).
    paths: HashMap<String, usize>,
    /// Key → the first candidate with it.
    keys: HashMap<String, usize>,
    /// What keys end with after a `/` → the candidate ending so with the
    /// shortest path (then the smallest; then the first).
    tails: HashMap<String, usize>,
}

impl Resolver {
    pub fn new(candidates: Vec<(String, String)>) -> Resolver {
        let mut paths = HashMap::with_capacity(candidates.len());
        let mut keys = HashMap::with_capacity(candidates.len());
        let mut tails: HashMap<String, usize> = HashMap::new();
        for (i, (_, p)) in candidates.iter().enumerate() {
            paths.entry(p.clone()).or_insert(i);
            let k = link_key(p);
            for (at, _) in k.match_indices('/') {
                let tail = &k[at + 1..];
                match tails.get_mut(tail) {
                    Some(best) => {
                        let b = &candidates[*best].1;
                        if p.len() < b.len() || (p.len() == b.len() && p < b) {
                            *best = i;
                        }
                    }
                    None => {
                        tails.insert(tail.to_string(), i);
                    }
                }
            }
            keys.entry(k).or_insert(i);
        }
        Resolver {
            candidates,
            paths,
            keys,
            tails,
        }
    }

    /// The `(id, path)` pairs it resolves to.
    pub fn candidates(&self) -> &[(String, String)] {
        &self.candidates
    }

    pub fn resolve(&self, link: &Link, from_path: &str) -> Option<&str> {
        self.find(link, from_path).map(|(id, _)| id.as_str())
    }

    /// The `(id, path)` a link resolves to.
    pub fn find(&self, link: &Link, from_path: &str) -> Option<&(String, String)> {
        let found = if link.target.is_empty() {
            self.paths.get(from_path)
        } else {
            let relative = if link.kind == LinkKind::Markdown {
                join_relative(paths::parent(from_path), &link.target)
                    .and_then(|joined| self.keys.get(&link_key(&joined)))
            } else {
                None
            };
            relative.or_else(|| {
                let key = link_key(&link.target);
                self.keys.get(&key).or_else(|| self.tails.get(&key))
            })
        };
        found.map(|&i| &self.candidates[i])
    }

    /// Whether a path, or the end of one after a `/`, has the key `key`
    /// (lower case, without `.md`): a wiki link to it finds something.
    pub fn knows(&self, key: &str) -> bool {
        self.keys.contains_key(key) || self.tails.contains_key(key)
    }
}

/// The entries (ids among the resolver's candidates) the note at
/// `from_path` links to or embeds, each once, in the order they first appear.
pub fn linked_ids(text: &str, from_path: &str, links: &Resolver) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in analyze(text).links {
        if let Some(id) = links.resolve(&l, from_path)
            && !out.iter().any(|o| o == id)
        {
            out.push(id.to_string());
        }
    }
    out
}

fn join_relative(folder: &str, target: &str) -> Option<String> {
    let mut segs: Vec<&str> = if folder.is_empty() {
        vec![]
    } else {
        folder.split('/').collect()
    };
    for s in target.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                segs.pop()?;
            }
            s => segs.push(s),
        }
    }
    Some(segs.join("/"))
}

/// Rewrite wiki links pointing at a renamed note. Returns `None` if nothing changed.
/// `resolves_to_renamed` decides, per link, whether it targeted the renamed note.
pub fn rewrite_links(
    text: &str,
    new_target: &str,
    mut resolves_to_renamed: impl FnMut(&Link) -> bool,
) -> Option<String> {
    rewrite_links_with(text, |l| {
        resolves_to_renamed(l).then(|| new_target.to_string())
    })
}

/// Rewrite wiki links to point at what `new_target` gives for them (links
/// it gives nothing for stay). Returns `None` if nothing changed.
pub fn rewrite_links_with(
    text: &str,
    mut new_target: impl FnMut(&Link) -> Option<String>,
) -> Option<String> {
    let info = analyze(text);
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut changed = false;
    for l in info.links.iter() {
        let Some(target) = new_target(l) else {
            continue;
        };
        let replacement = match l.kind {
            LinkKind::Wiki => {
                let mut s = String::new();
                if l.embed {
                    s.push('!');
                }
                s.push_str("[[");
                s.push_str(&target);
                if let Some(h) = &l.heading {
                    s.push('#');
                    s.push_str(h);
                }
                if let Some(a) = &l.alias {
                    s.push('|');
                    s.push_str(a);
                }
                s.push_str("]]");
                s
            }
            LinkKind::Markdown => continue,
        };
        out.push_str(&text[last..l.start]);
        out.push_str(&replacement);
        last = l.end;
        changed = true;
    }
    if !changed {
        return None;
    }
    out.push_str(&text[last..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_handles_any_input() {
        assert_eq!(
            percent_decode("Daily%20notes/2026%2D10.md"),
            "Daily notes/2026-10.md"
        );
        // `%` before multibyte characters or at the end must not panic.
        for s in ["notes/50%増.md", "a%a€b", "%", "%2", "100%", "%€€", "%%41"] {
            let _ = percent_decode(s);
        }
        assert_eq!(percent_decode("50%増"), "50%増");
        assert_eq!(percent_decode("%%41"), "%A");
        // Invalid UTF-8 after decoding falls back to the input.
        assert_eq!(percent_decode("%FF"), "%FF");
    }

    #[test]
    fn markdown_destinations_as_commonmark_reads_them() {
        let target = |text: &str| -> Vec<(String, usize, usize)> {
            analyze(text)
                .links
                .into_iter()
                .map(|l| (l.target, l.start, l.end))
                .collect()
        };
        // Balanced parentheses belong to the destination, and so does an
        // escaped one; the link ends at its own `)`.
        let t = "[b](../Archive/(old)/Pay.md) x";
        assert_eq!(target(t), [("../Archive/(old)/Pay.md".into(), 0, 28)]);
        assert_eq!(target("[b](a\\(b.md)"), [("a(b.md".into(), 0, 12)]);
        // `<…>` may hold spaces; a title may follow, in quotes or parentheses.
        assert_eq!(target("[b](<My Notes/A b.md>)")[0].0, "My Notes/A b.md");
        assert_eq!(target("[b](a.md \"t (x\")")[0], ("a.md".into(), 0, 16));
        assert_eq!(target("[b](a.md (t))")[0], ("a.md".into(), 0, 13));
        // Not links (a space without `<…>`, unbalanced): none.
        assert!(target("[b](My Note.md)").is_empty());
        assert!(target("[b](a(b.md").is_empty());
    }

    #[test]
    fn linked_ids_are_the_entries_a_note_points_at() {
        let cands = Resolver::new(vec![
            ("p".to_string(), "photo.png".to_string()),
            ("d".to_string(), "Docs/report.pdf".to_string()),
            ("n".to_string(), "Other.md".to_string()),
        ]);
        let text =
            "![[photo.png]] see [[Other]] and [r](Docs/report.pdf), ![[photo.png]] [[gone.png]]";
        assert_eq!(
            linked_ids(text, "2026-10-25 09.15.md", &cands),
            ["p", "n", "d"]
        );
        assert!(linked_ids("no links", "a.md", &cands).is_empty());
    }

    #[test]
    fn extracts_links_tags_headings() {
        let src = "---\ntags: [project, \"home\"]\n---\n# Title #notatag\nSee [[Other Note|alias]] and [[Folder/Deep#Sec]].\n![[image.png]] [doc](../Docs/My%20Doc.md) [web](https://x.y)\nA #tag and #nested/tag but not#this or #123.\n`[[code]] #code`\n```\n[[fenced]] #fenced\n```\n";
        let info = analyze(src);
        let targets: Vec<_> = info.links.iter().map(|l| l.target.as_str()).collect();
        assert_eq!(
            targets,
            vec![
                "Other Note",
                "Folder/Deep",
                "image.png",
                "../Docs/My Doc.md"
            ]
        );
        assert_eq!(info.links[0].alias.as_deref(), Some("alias"));
        assert_eq!(info.links[1].heading.as_deref(), Some("Sec"));
        assert!(info.links[2].embed);
        assert_eq!(
            info.tags,
            vec!["project", "home", "notatag", "tag", "nested/tag"]
        );
        assert_eq!(info.headings[0].text, "Title #notatag");
        assert_eq!(
            &src[info.links[0].start..info.links[0].end],
            "[[Other Note|alias]]"
        );
    }

    #[test]
    fn tags_after_a_hash() {
        let t = tag_after_hash;
        assert_eq!(t(None, "work"), Some(4));
        assert_eq!(t(Some(' '), "to-read now"), Some(7));
        assert_eq!(t(Some('('), "a_b)"), Some(3));
        assert_eq!(t(Some(','), "tag"), Some(3));
        assert_eq!(t(None, "garden/tomatoes."), Some(15));
        // A `/` at the end isn't part of it.
        assert_eq!(t(None, "work/"), Some(4));
        assert_eq!(t(None, "work// x"), Some(4));
        assert_eq!(t(None, "café"), Some(5));
        assert_eq!(t(None, "12a"), Some(3));
        // Inside a word or a link, only digits, or nothing.
        assert_eq!(t(Some('a'), "tag"), None);
        assert_eq!(t(Some('/'), "fragment"), None);
        assert_eq!(t(Some('#'), "tag"), None);
        assert_eq!(t(None, "123"), None);
        assert_eq!(t(None, "123/"), None);
        assert_eq!(t(None, "/"), None);
        assert_eq!(t(None, " Title"), None);
        assert_eq!(t(None, ""), None);
        // What the index finds.
        let info = analyze("#start a,#comma (#paren) #work/ #a/b/. x#no #1\n");
        assert_eq!(info.tags, vec!["start", "comma", "paren", "work", "a/b"]);
    }

    #[test]
    fn tag_lengths() {
        let t = |s: &str| html_tag_len(s.as_bytes());
        assert_eq!(t("<b>x"), Some(3));
        assert_eq!(t("</b >x"), Some(5));
        assert_eq!(t("<a href=\"x y\" title='z' data-x=1 disabled>"), Some(42));
        assert_eq!(t("<br/>"), Some(5));
        assert_eq!(t("<!-- c -->x"), Some(10));
        assert_eq!(t("<!-->x"), Some(5));
        assert_eq!(t("<a href=\"x>"), None);
        assert_eq!(t("<a href=>"), None);
        assert_eq!(t("<1>"), None);
        assert_eq!(t("< b>"), None);
        assert_eq!(t("<a@b>"), None);
        assert_eq!(t("<b"), None);
    }

    #[test]
    fn shown_text_has_no_html_outside_code() {
        assert_eq!(
            shown_text(
                "A <span style=\"color: red\">word</span>.\n`<b>` <b>x</b>\n```\n<i>\n```\n    <u>\n"
            ),
            "A word.\n`<b>` x\n```\n<i>\n```\n    <u>\n"
        );
    }

    #[test]
    fn html_is_not_tags_or_links() {
        let info = analyze(
            "# <span style=\"color: #e44045\">Red</span> title\n\
             A <span style=\"background-color: #ffd0004d\">#real</span> tag, \
             <a title=\"[[no]] #no\">x</a> <!-- #no [[no]] --> \\<b #yes>\n",
        );
        assert_eq!(info.tags, vec!["real", "yes"]);
        assert!(info.links.is_empty());
        assert_eq!(info.headings[0].text, "Red title");
    }

    #[test]
    fn resolution() {
        let c = vec![
            ("a".to_string(), "Note.md".to_string()),
            ("b".to_string(), "Deep/Folder/Note.md".to_string()),
            ("c".to_string(), "Folder/Other.md".to_string()),
            ("d".to_string(), "Docs/My Doc.md".to_string()),
        ];
        let wl = |t: &str| Link {
            kind: LinkKind::Wiki,
            target: t.into(),
            heading: None,
            alias: None,
            embed: false,
            start: 0,
            end: 0,
        };
        assert_eq!(resolve(&wl("note"), "x.md", &c), Some("a"));
        assert_eq!(resolve(&wl("Folder/Note"), "x.md", &c), Some("b"));
        assert_eq!(resolve(&wl("Other"), "x.md", &c), Some("c"));
        assert_eq!(resolve(&wl("Missing"), "x.md", &c), None);
        let ml = Link {
            kind: LinkKind::Markdown,
            target: "../Docs/My Doc.md".into(),
            ..wl("")
        };
        assert_eq!(resolve(&ml, "Folder/Other.md", &c), Some("d"));
        let r = Resolver::new(c.clone());
        assert_eq!(r.resolve(&wl("note"), "x.md"), Some("a"));
        assert_eq!(r.resolve(&wl("Folder/Note"), "x.md"), Some("b"));
        assert_eq!(r.resolve(&wl("Other"), "x.md"), Some("c"));
        assert_eq!(r.resolve(&wl("Missing"), "x.md"), None);
        assert_eq!(r.resolve(&ml, "Folder/Other.md"), Some("d"));
        assert_eq!(r.resolve(&wl(""), "Folder/Other.md"), Some("c"));
    }

    #[test]
    fn rewrite() {
        let t = "a [[Old]] b [[old#H|x]] c [[Other]]";
        let r = rewrite_links(t, "New", |l| l.target.eq_ignore_ascii_case("old")).unwrap();
        assert_eq!(r, "a [[New]] b [[New#H|x]] c [[Other]]");
    }
}
