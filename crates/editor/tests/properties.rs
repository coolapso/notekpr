//! Property tests for the editor's document model (native: `cargo test -p
//! notekpr-editor`). Random text is biased towards Markdown syntax and
//! multibyte characters — the inputs behind the crashes found in review.
//! `PROPTEST_CASES` raises the number of cases.
#![cfg(not(target_arch = "wasm32"))]

use notekpr_core::textdiff;
use notekpr_editor::callout;
use notekpr_editor::change::{Assoc, ChangeSet};
use notekpr_editor::code::{self, Carry, FenceInfo, Indent};
use notekpr_editor::color::{Color, Kind};
use notekpr_editor::decorations::Decorations;
use notekpr_editor::html::{self, BlockKind};
use notekpr_editor::state::{EditorState, Origin, Selection, Transaction, merge_native};
use notekpr_editor::syntax::{self, Block, CalloutLine, TableKey};
use notekpr_editor::text::Text;
use notekpr_editor::{commands, edits_fit, rebase};
use proptest::prelude::*;
use std::rc::Rc;

const ALPHABET: &[char] = &[
    'a', 'b', 'Z', '1', ' ', ' ', '\n', '\n', '\t', '#', '#', '*', '_', '`', '`', '~', '=', '[',
    ']', '(', ')', '!', '|', '|', '\\', '/', ':', '.', '-', '-', '>', '%', '<', '&', '"', '\'',
    'x', 'é', '€', '増', '😀', '\u{a0}', '\u{301}', '$', '$', '{', '}',
];

/// Lines that matter for block classification across lines.
const LINES: &[&str] = &[
    "```",
    "$$",
    "$$ x",
    "x $$",
    "  $$",
    "$$x$$",
    "```rust",
    "```c title=a.c hl=2,4-5",
    "```python ln=false hl:1",
    "```yaml vl=false",
    "/* open",
    "close */",
    "    indented",
    "\tx",
    "  ",
    "\"\"\"",
    "~~~",
    "---",
    "...",
    "| a | b |",
    "| - | - |",
    "| :-- | --: |",
    "a | b",
    "- | -",
    "| x |",
    "",
    "text",
    "# h",
    "> q",
    ">",
    "> [!note] Title",
    "> [!TIP]-",
    "> > [!bug] x",
    ">> [!faq]+ Why?",
    "> > x",
    "> [!x](y)",
    "- item",
    "- ",
    "  indented",
    "  - nested",
    "    - deeper",
    "\t- tabbed",
    "* * *",
    "1. one",
    "    ```",
    "<div>",
    "</div>",
    "<details open>",
    "<!-- c",
    "-->",
    "<!-- x -->",
    "<!-- widths: 80 auto -->",
    "<!-- widths: 9 -->",
    "<pre>",
    "</pre>",
    "<img src=\"a.png\" width=300>",
    "<span>",
    "<b>x</b>",
    "<?php",
    "<!X",
    ">",
];

fn text(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(ALPHABET), 0..max)
        .prop_map(|v| v.into_iter().collect())
}

/// Text made of whole lines, many of them block syntax.
fn lines_text(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            3 => prop::sample::select(LINES).prop_map(str::to_string),
            1 => text(12).prop_map(|t| t.replace('\n', " ")),
        ],
        1..max,
    )
    .prop_map(|v| v.join("\n"))
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(512)
}

fn boundaries(t: &str) -> Vec<usize> {
    t.char_indices().map(|(i, _)| i).chain([t.len()]).collect()
}

/// A random replacement on `t`: `(from, to, insert)` on character boundaries.
fn edit_on(t: &str, a: prop::sample::Index, b: prop::sample::Index) -> (usize, usize) {
    let bs = boundaries(t);
    let (x, y) = (bs[a.index(bs.len())], bs[b.index(bs.len())]);
    (x.min(y), x.max(y))
}

/// Text content of rendered line HTML: tags removed, entities decoded.
fn text_of(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Pieces of HTML, many of them hostile, for the sanitizer.
const HTML_PIECES: &[&str] = &[
    "<script>",
    "</script>",
    "<style>",
    "</style>",
    "<b>",
    "</b>",
    "<i>",
    "</div>",
    "<div>",
    "<a href=\"javascript:alert(1)\">",
    "<a href=x title='t\"'>",
    "</a>",
    "<img src=x onerror=alert(1)>",
    "<img src=\"a.png\" width=30 alt=\"&lt;\">",
    "<div style=\"position:fixed\" class=\"wl\" id=app data-note=1>",
    "<!--",
    "-->",
    "<![CDATA[",
    "]]>",
    "<svg>",
    "</svg>",
    "<math>",
    "<textarea>",
    "</textarea>",
    "<title>",
    "</title>",
    "<plaintext>",
    "<noscript>",
    "</noscript>",
    "<iframe srcdoc=x>",
    "</iframe>",
    "<details open>",
    "<summary>",
    "&lt;",
    "&#60;",
    "&#x3C;script",
    "&amp;",
    "&",
    "\"",
    "'",
    "=",
    "\r",
    "&#13;",
    "<",
    ">",
    "/",
    " ",
    "\n",
    "<td colspan=3 rowspan=x>",
    "<table>",
    "<tr>",
    "<p align=center onclick=x>",
    "\0",
    "<xmp>",
    "</xmp>",
    "<template>",
    "</",
    "<!DOCTYPE html>",
    "<?xml?>",
    "<br/>",
    "<ol start=-2 reversed type=I>",
    "<span lang=en dir=rtl>",
    "<b <i>",
    "<a\nhref=x>",
    "<form action=/x>",
    "<input name=pw>",
    "<object data=x>",
    "<embed src=x>",
    "<span style=\"color: red; background: url(x) #00f\">",
    "<font color=\"0f0\" face=x>",
    "</font>",
    "<mark style='background: hsl(50 100% 50% / .5)'>",
    "</mark>",
    "<span class=\"fg-red bg-pink wl\">",
    "</span>",
];

/// Lines of text with colors from the toolbar and from other editors,
/// other HTML and Markdown, for the color commands.
fn colored_text() -> impl Strategy<Value = String> {
    const PIECES: &[&str] = &[
        "word",
        "a b",
        " ",
        " ",
        "é",
        "😀",
        "<span style=\"color: #e44045\">",
        "<span style=\"background-color: #ffd0004d\">",
        "<span style=\"color: red; background: yellow\">",
        "</span>",
        "</span>",
        "<font color=blue>",
        "</font>",
        "<mark style=\"background: gold\">",
        "</mark>",
        "<b>",
        "</b>",
        "**",
        "`",
        "[[n]]",
        "[l](u)",
        "|",
        "\\*",
        "<!-- c -->",
        "https://x.y",
        "#tag",
    ];
    const STARTS: &[&str] = &["", "", "", "# ", "- ", "- [ ] ", "> ", "| ", "    "];
    let line = (
        prop::sample::select(STARTS),
        prop::collection::vec(prop::sample::select(PIECES), 0..12),
    )
        .prop_map(|(start, pieces)| format!("{start}{}", pieces.concat()));
    prop::collection::vec(
        prop_oneof![8 => line, 1 => prop::sample::select(LINES).prop_map(str::to_string)],
        1..5,
    )
    .prop_map(|v| v.join("\n"))
}

/// A line without the tags of its elements: what it shows.
fn shown(line: &str, block: &Block) -> String {
    let s = syntax::style_line(line, block, &|_| true);
    let mut tag = vec![false; line.len()];
    for e in &s.elements {
        tag[e.open.0..e.open.1].fill(true);
        tag[e.close.0..e.close.1].fill(true);
    }
    line.char_indices()
        .filter(|(i, _)| !tag[*i])
        .map(|(_, c)| c)
        .collect()
}

fn html_soup() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            4 => prop::sample::select(HTML_PIECES).prop_map(str::to_string),
            1 => text(6),
        ],
        0..40,
    )
    .prop_map(|v| v.concat())
}

/// `html` sanitized, links and images written out with their targets.
fn sanitize(src: &str) -> String {
    let link = |href: &str, attrs: &str| {
        let mut o = String::from("<a href=\"");
        syntax::escape(href, &mut o);
        format!("{o}\"{attrs}>")
    };
    let image = |src: &str, alt: &str, attrs: &str| {
        let (mut s, mut a) = (String::new(), String::new());
        syntax::escape(src, &mut s);
        syntax::escape(alt, &mut a);
        format!("<img src=\"{s}\" alt=\"{a}\"{attrs}>")
    };
    html::sanitize(
        src,
        &html::Urls {
            link: &link,
            image: &image,
        },
    )
}

/// The tokens a browser reads from `html` (outside raw text, which the
/// sanitizer's output never opens).
fn tokens(html: &str) -> Vec<html5ever::tokenizer::Token> {
    use html5ever::tendril::StrTendril;
    use html5ever::tokenizer::*;
    struct Collect(std::cell::RefCell<Vec<Token>>);
    impl TokenSink for Collect {
        type Handle = ();
        fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
            self.0.borrow_mut().push(token);
            TokenSinkResult::Continue
        }
    }
    let tok = Tokenizer::new(Collect(Default::default()), TokenizerOpts::default());
    let input = BufferQueue::default();
    input.push_back(StrTendril::from_slice(html));
    let _ = tok.feed(&input);
    tok.end();
    tok.sink.0.into_inner()
}

/// The one-pass classifier the editor used before blocks were computed
/// incrementally — the specification [`syntax::classify`] must still meet.
fn reference_classify(lines: &[&str]) -> Vec<Block> {
    use syntax::{Row, list_marker, table_cell_texts, task_box};
    fn fence_of(line: &str) -> Option<(&str, &str)> {
        let t = line.trim_start();
        if line.len() - t.len() > 3 {
            return None;
        }
        for f in ["```", "~~~"] {
            if let Some(rest) = t.strip_prefix(f) {
                let ticks = f.chars().next().unwrap();
                return Some((f, rest.trim_start_matches(ticks).trim()));
            }
        }
        None
    }
    let is_hr = |line: &str| {
        let t: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        t.len() >= 3
            && (t.chars().all(|c| c == '-')
                || t.chars().all(|c| c == '*')
                || t.chars().all(|c| c == '_'))
    };
    let is_table_line = |line: &str| line.trim_start().starts_with('|');
    let continues_table = |line: &str| {
        is_table_line(line)
            || (!syntax::table_pipes(line).is_empty()
                && !line.trim().is_empty()
                && notekpr_core::markdown::heading(line).is_none()
                && !line.trim_start().starts_with('>')
                && list_marker(line).is_none())
    };
    let delimiter_row = |line: &str| -> Option<Vec<syntax::Align>> {
        let cells = table_cell_texts(line);
        if cells.is_empty() {
            return None;
        }
        cells
            .iter()
            .map(|c| {
                let (l, r) = (c.starts_with(':'), c.ends_with(':'));
                let dashes = c.trim_matches(':');
                if dashes.is_empty() || !dashes.bytes().all(|b| b == b'-') {
                    return None;
                }
                Some(match (l, r) {
                    (true, true) => syntax::Align::Center,
                    (false, true) => syntax::Align::Right,
                    (true, false) => syntax::Align::Left,
                    (false, false) => syntax::Align::None,
                })
            })
            .collect()
    };
    let table_start = |i: usize| -> Option<Vec<syntax::Align>> {
        let (line, next) = (lines[i], *lines.get(i + 1)?);
        if !is_table_line(line)
            && (syntax::table_pipes(line).is_empty() || syntax::table_pipes(next).is_empty())
        {
            return None;
        }
        delimiter_row(next).filter(|a| a.len() == table_cell_texts(line).len())
    };
    let mut out = Vec::with_capacity(lines.len());
    // The open fence: its characters, options, lines so far, carry and guides.
    let mut fence: Option<(String, Rc<FenceInfo>, u32, Carry, Indent)> = None;
    let mut in_fm = lines.first().is_some_and(|l| l.trim_end() == "---");
    // After a list item with text: lines that start no block continue it.
    let mut lazy: Option<bool> = None;
    // The columns the open list items are indented by, outermost first:
    // kept over blank lines, closed by any other line that isn't an item.
    let mut list: Vec<usize> = vec![];
    // The open block quotes, outermost first: a callout's look and number,
    // or nothing for a plain quote; whether the last line of them ended in
    // text that a line without markers continues.
    let mut quotes: Vec<Option<(callout::Kind, usize)>> = vec![];
    let mut quote_text = false;
    let mut callouts = 0;
    // The numbers of the callouts each line is in (for their last lines).
    let mut in_callouts: Vec<Vec<usize>> = vec![vec![]; lines.len()];
    let callout_line = |quotes: &[Option<(callout::Kind, usize)>], title, lazy| {
        let mut open = quotes.iter().flatten().rev();
        match open.next() {
            Some(&(kind, _)) => Block::Callout(CalloutLine {
                kind,
                outer: open.next().map(|o| o.0),
                title,
                lazy,
                last: false,
            }),
            None if lazy => Block::Lazy { quote: true },
            None => Block::Quote,
        }
    };
    let continues = |line: &str| {
        let t = line.trim_start();
        !t.is_empty()
            && fence_of(line).is_none()
            && notekpr_core::markdown::heading(line).is_none()
            && !(is_hr(line) && !t.starts_with("- "))
            && !t.starts_with('>')
            && list_marker(line).is_none()
            && !BlockKind::start(line).is_some_and(BlockKind::interrupts_paragraph)
    };
    // The open HTML block, and where it ends.
    let mut html: Option<BlockKind> = None;
    // A table's widths line, and its line: the table right under it takes
    // its widths.
    let mut widths_line: Option<(usize, Vec<Option<u16>>)> = None;
    let html_last = |kind: BlockKind, i: usize| match lines.get(i + 1) {
        None => true,
        Some(next) if kind.ends_at_blank() => next.trim().is_empty(),
        Some(_) => kind.ends_on(lines[i]),
    };
    // `$$` not escaped by a backslash, from byte `from` of `line`.
    let has_dollars = |line: &str, from: usize| {
        let b = line.as_bytes();
        let mut j = 0;
        while j + 1 < b.len() {
            if b[j] == b'\\' && b[j + 1].is_ascii_punctuation() {
                j += 2;
                continue;
            }
            if j >= from && b[j] == b'$' && b[j + 1] == b'$' {
                return true;
            }
            j += 1;
        }
        false
    };
    // A block of display math: `$$` starting a line (three spaces at most)
    // that doesn't close on it.
    let opens_math = |line: &str| {
        let t = line.trim_start_matches(' ');
        line.len() - t.len() <= 3 && t.starts_with("$$") && !has_dollars(t, 2)
    };
    // The open block of display math, and whether it is in a list.
    let mut math: Option<bool> = None;
    let mut queued: std::collections::VecDeque<Block> = Default::default();
    for (i, line) in lines.iter().enumerate() {
        if let Some(b) = queued.pop_front() {
            out.push(b);
            continue;
        }
        if in_fm {
            if i == 0 {
                out.push(Block::FrontmatterFence);
                continue;
            }
            if line.trim_end() == "---" || line.trim_end() == "..." {
                in_fm = false;
                out.push(Block::FrontmatterFence);
            } else {
                out.push(Block::Frontmatter);
            }
            continue;
        }
        if let Some((f, info, n, carry, indent)) = &mut fence {
            if let Some((g, rest)) = fence_of(line)
                && g == f
                && rest.is_empty()
            {
                out.push(Block::Fence {
                    info: info.clone(),
                    open: false,
                });
                fence = None;
                continue;
            }
            *n += 1;
            let (guides, next) = indent.line(line, lines.get(i + 1).copied());
            *indent = next;
            out.push(Block::Code {
                info: info.clone(),
                carry: *carry,
                hl: info.highlighted(*n),
                guides: if info.guides { guides } else { (0, 0) },
            });
            *carry = code::carry_after(line, &info.lang, *carry);
            continue;
        }
        if let Some(kind) = html {
            let last = html_last(kind, i);
            out.push(Block::Html { kind, last });
            if last {
                html = None;
            }
            continue;
        }
        if let Some(in_list) = math {
            if line.trim().is_empty() {
                // Never closed: the blank line ends it.
                out.push(Block::Blank);
                math = None;
                lazy = None;
                continue;
            }
            if continues(line) {
                let close = has_dollars(line, 0);
                out.push(Block::Math { open: false, close });
                if close {
                    math = None;
                    if in_list {
                        lazy = Some(false);
                    }
                }
                continue;
            }
            // A block of its own ends the paragraph, and the math in it
            // that never closed: the line is read as after that paragraph.
            math = None;
            if in_list {
                lazy = Some(false);
            }
        }
        if !list.is_empty() && opens_math(line) {
            out.push(Block::Math {
                open: true,
                close: false,
            });
            math = Some(true);
            lazy = None;
            continue;
        }
        if let Some(quote) = lazy {
            if continues(line) {
                out.push(Block::Lazy { quote });
                continue;
            }
            lazy = None;
        }
        if !quotes.is_empty() && !line.trim_start().starts_with('>') {
            if quote_text && continues(line) {
                in_callouts[i] = quotes.iter().flatten().map(|c| c.1).collect();
                out.push(callout_line(&quotes, false, true));
                continue;
            }
            quotes.clear();
        }
        if let Some((f, info)) = fence_of(line) {
            list.clear();
            let info = Rc::new(FenceInfo::parse(info));
            fence = Some((
                f.to_string(),
                info.clone(),
                0,
                Carry::None,
                Indent::default(),
            ));
            out.push(Block::Fence { info, open: true });
            continue;
        }
        if line.trim().is_empty() {
            out.push(Block::Blank);
        } else if let Some((lvl, _)) = notekpr_core::markdown::heading(line) {
            out.push(Block::Heading(lvl));
        } else if is_hr(line) && !line.trim_start().starts_with("- ") {
            out.push(Block::Hr);
        } else if line.trim_start().starts_with('>') {
            let at = line.len() - line.trim_start().trim_start_matches(['>', ' ', '\t']).len();
            let (k, text) = (line[..at].matches('>').count(), &line[at..]);
            if k < quotes.len() && !(quote_text && continues(text)) {
                quotes.truncate(k);
            }
            let mut title = false;
            while quotes.len() < k {
                let c = (quotes.len() + 1 == k)
                    .then(|| callout::header(text))
                    .flatten()
                    .map(|h| {
                        callouts += 1;
                        (h.kind, callouts)
                    });
                title = c.is_some();
                quotes.push(c);
            }
            quote_text = !text.trim().is_empty();
            in_callouts[i] = quotes.iter().flatten().map(|c| c.1).collect();
            out.push(callout_line(&quotes, title, false));
        } else if let Some((indent, len, ordered)) = list_marker(line) {
            let col = line[..indent]
                .chars()
                .fold(0, |c, ch| if ch == '\t' { c / 4 * 4 + 4 } else { c + 1 });
            list.retain(|&c| c < col);
            out.push(Block::List {
                ordered,
                task: task_box(&line[indent + len..]),
                depth: list.len().min(255) as u8,
            });
            list.push(col);
            if !line[indent + len..].trim().is_empty() {
                lazy = Some(false);
            }
        } else if let Some(kind) = BlockKind::start(line).filter(|k| {
            k.interrupts_paragraph()
                || !matches!(
                    out.last(),
                    Some(Block::Paragraph | Block::PipeText | Block::Math { .. })
                )
        }) {
            let last = html_last(kind, i);
            out.push(Block::Html { kind, last });
            if !last {
                html = Some(kind);
            }
            if let Some(w) = syntax::column_widths(line).filter(|_| last) {
                widths_line = Some((i, w));
            }
        } else if opens_math(line) {
            out.push(Block::Math {
                open: true,
                close: false,
            });
            math = Some(false);
        } else if let Some(align) = table_start(i) {
            let end = (i + 2..lines.len())
                .find(|&j| !continues_table(lines[j]))
                .unwrap_or(lines.len());
            let widths = widths_line
                .take()
                .filter(|(at, _)| at + 1 == i)
                .map(|(_, w)| w)
                .unwrap_or_default();
            out.push(Block::Table {
                row: Row::Header,
                align: align.clone(),
                widths: widths.clone(),
            });
            queued.push_back(Block::Table {
                row: Row::Delimiter,
                align: align.clone(),
                widths: widths.clone(),
            });
            for _ in i + 2..end {
                queued.push_back(Block::Table {
                    row: Row::Body,
                    align: align.clone(),
                    widths: widths.clone(),
                });
            }
        } else if is_table_line(line) {
            let end = (i..lines.len())
                .find(|&j| !is_table_line(lines[j]))
                .unwrap_or(lines.len());
            out.push(Block::PipeText);
            queued.extend((i + 1..end).map(|_| Block::PipeText));
        } else {
            out.push(Block::Paragraph);
        }
        if !matches!(out.last(), Some(Block::List { .. } | Block::Blank)) {
            list.clear();
        }
    }
    // A callout's last line: the next one isn't in it.
    for (i, b) in out.iter_mut().enumerate() {
        if let Block::Callout(c) = b {
            let me = in_callouts[i].last();
            c.last = !in_callouts
                .get(i + 1)
                .is_some_and(|next| me.is_some_and(|m| next.contains(m)));
        }
    }
    out
}

/// A color on `x..y` of `t` changes only tags, never what a line shows or
/// how its lines are read, and gives the selected text that can have colors
/// the color asked for (or none).
fn check_colors(
    t: &str,
    x: usize,
    y: usize,
    kind: Kind,
    color: Option<Color>,
) -> Result<(), TestCaseError> {
    use commands::Command::*;
    let mut st = EditorState::new(t.to_string());
    st.set_selection(Selection::new(x, y));
    let cmd = match kind {
        Kind::Text => TextColor(color),
        Kind::Background => Background(color),
    };
    let before: Vec<(String, Block)> = (0..st.doc().line_count())
        .map(|i| (st.doc().line(i).to_string(), st.block(i).clone()))
        .collect();
    let Some(tr) = commands::command(&st, cmd) else {
        return Ok(());
    };
    let changes = tr.changes.clone();
    // A caret on a blank line gets an empty pair to type into: the lines are
    // read as if a letter were typed there. The line may join a block above
    // it (e.g. an HTML block, which only a blank line ends) or take lines
    // below into its own.
    let as_typed = (x == y && before[st.doc().line_of(x)].1 == Block::Blank).then(|| {
        let li = st.doc().line_of(x);
        let mut lines: Vec<String> = before.iter().map(|(l, _)| l.clone()).collect();
        lines[li].insert(x - st.doc().line_start(li), 'x');
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        (li, syntax::classify(&lines))
    });
    st.apply(tr);
    prop_assert_eq!(st.doc().line_count(), before.len());
    for (i, (line, block)) in before.iter().enumerate() {
        match &as_typed {
            // In an HTML block or a block of display math the pair shows as
            // the source it is, as anything typed into one does.
            Some((li, _))
                if i == *li && matches!(st.block(i), Block::Html { .. } | Block::Math { .. }) =>
            {
                continue;
            }
            Some((li, _)) if i == *li => {}
            Some((_, typed)) => {
                prop_assert_eq!(
                    st.block(i),
                    &typed[i],
                    "{:?} → {:?}",
                    line,
                    st.doc().line(i)
                );
            }
            None => {
                prop_assert_eq!(st.block(i), block, "{:?} → {:?}", line, st.doc().line(i));
            }
        }
        prop_assert_eq!(
            shown(st.doc().line(i), st.block(i)),
            shown(line, block),
            "{:?} → {:?}",
            line,
            st.doc().line(i)
        );
    }
    let old = Text::new(
        before
            .iter()
            .map(|(l, _)| l.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    for (i, (line, block)) in before.iter().enumerate() {
        let s = syntax::style_line(line, block, &|_| true);
        let Some(from) = s.inline_from else { continue };
        let ls = old.line_start(i);
        let mut tag = vec![false; line.len()];
        for e in &s.elements {
            tag[e.open.0..e.open.1].fill(true);
            tag[e.close.0..e.close.1].fill(true);
        }
        // (A caret colors the text or word around it.)
        // (Lines where tags would join what they kept apart stay as
        // they were.)
        let unchanged = st.doc().line(i) == line.as_str();
        for (p, ch) in line.char_indices().filter(|_| x < y && !unchanged) {
            let at = ls + p;
            // Not colored: pipes, unpaired tags and a line break (`\` at the end).
            let skip = s.flags[p] & (syntax::PIPE | syntax::HTML) != 0 || &line[p..] == "\\";
            if at < x || at >= y || p < from || tag[p] || ch.is_whitespace() || skip {
                continue;
            }
            let to = changes.map_pos(at, Assoc::After);
            let li = st.doc().line_of(to);
            let now = syntax::style_line(st.doc().line(li), st.block(li), &|_| true);
            let got = syntax::colors(now.flags[to - st.doc().line_start(li)]).get(kind);
            prop_assert_eq!(got, color, "{:?} at {} in {:?}", ch, p, st.doc().line(li));
        }
    }
    Ok(())
}

/// Found by `colors_change_only_tags_and_color_the_selection` with 20,000
/// cases: a color on the blank line after an HTML block makes that line part
/// of the block, as typing there would.
#[test]
fn a_color_after_an_html_block_joins_it_as_typing_would() {
    for kind in [Kind::Text, Kind::Background] {
        check_colors("</mark>\n", 8, 8, kind, Some(Color::Gray)).unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    /// The line state machine classifies exactly like the one-pass classifier.
    #[test]
    fn classification_matches_the_reference(t in prop_oneof![lines_text(24), text(160)]) {
        let lines: Vec<&str> = t.split('\n').collect();
        prop_assert_eq!(syntax::classify(&lines), reference_classify(&lines));
    }

    /// Re-classifying around edits gives what classifying from scratch gives,
    /// and every line whose block changed is reported for redrawing.
    #[test]
    fn incremental_blocks_match_a_full_classification(
        t in lines_text(24),
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<prop::sample::Index>(), prop_oneof![lines_text(3), text(6)]), 1..6),
    ) {
        let mut doc = Text::new(t);
        let mut deco = Decorations::new(&doc);
        for (a, b, ins) in edits {
            let before: Vec<Block> = deco.blocks().to_vec();
            let (from, to) = edit_on(doc.as_str(), a, b);
            let change = ChangeSet::replace(doc.len(), from, to, &ins);
            let splices = doc.apply(&change);
            let dirty = deco.update(&doc, &splices);
            let lines: Vec<&str> = doc.as_str().split('\n').collect();
            prop_assert_eq!(deco.blocks().to_vec(), syntax::classify(&lines));
            prop_assert_eq!(doc.starts().len(), lines.len());
            // Unchanged lines (outside the splice) that changed block are redrawn.
            let Some(&sp) = splices.first() else {
                prop_assert!(dirty.is_empty());
                continue;
            };
            let delta = sp.new as isize - sp.old as isize;
            for (i, blk) in deco.blocks().iter().enumerate() {
                if sp.new_range().contains(&i) {
                    prop_assert!(dirty.iter().any(|r| r.contains(&i)));
                    continue;
                }
                let old_i = if i < sp.new_start { i } else { (i as isize - delta) as usize };
                if before.get(old_i) != Some(blk) {
                    prop_assert!(dirty.iter().any(|r| r.contains(&i)), "line {} not redrawn", i);
                }
            }
        }
    }

    #[test]
    fn line_index_follows_changes(t in text(120), edits in prop::collection::vec((any::<prop::sample::Index>(), any::<prop::sample::Index>(), text(8)), 1..8)) {
        let mut doc = Text::new(t.clone());
        let mut plain = t;
        let mut all = ChangeSet::empty(doc.len());
        for (a, b, ins) in edits {
            let (from, to) = edit_on(doc.as_str(), a, b);
            let c = ChangeSet::replace(doc.len(), from, to, &ins);
            plain.replace_range(from..to, &ins);
            doc.apply(&c);
            all = all.compose(&c);
            prop_assert_eq!(doc.as_str(), plain.as_str());
            prop_assert_eq!(doc.clone(), Text::new(plain.clone()));
        }
        let _ = all;
    }

    /// Composition, edit lists and diffs all describe the same change.
    #[test]
    fn change_sets_compose_and_convert(t in text(80), e1 in (any::<prop::sample::Index>(), any::<prop::sample::Index>(), text(6)), e2 in (any::<prop::sample::Index>(), any::<prop::sample::Index>(), text(6))) {
        let (f1, t1) = edit_on(&t, e1.0, e1.1);
        let c1 = ChangeSet::replace(t.len(), f1, t1, &e1.2);
        let mid = c1.apply(&t).unwrap();
        let (f2, t2) = edit_on(&mid, e2.0, e2.1);
        let c2 = ChangeSet::replace(mid.len(), f2, t2, &e2.2);
        let end = c2.apply(&mid).unwrap();
        let both = c1.compose(&c2);
        prop_assert_eq!(both.apply(&t).unwrap(), end.clone());
        let edits = both.to_edits();
        prop_assert!(edits_fit(&t, &edits));
        prop_assert_eq!(textdiff::apply(&t, &edits), end.clone());
        prop_assert_eq!(ChangeSet::from_edits(&t, &edits).unwrap().apply(&t).unwrap(), end.clone());
        prop_assert_eq!(ChangeSet::diff(&t, &end).apply(&t).unwrap(), end.clone());
        for p in boundaries(&t) {
            let q = both.map_pos(p, Assoc::After);
            prop_assert!(end.is_char_boundary(q));
            let q = both.map_pos(p, Assoc::Before);
            prop_assert!(end.is_char_boundary(q));
        }
    }

    /// Concurrent changes converge whichever is applied first, and rebasing
    /// local edits keeps both sides' text.
    #[test]
    fn concurrent_changes_converge(t in text(80), e1 in (any::<prop::sample::Index>(), any::<prop::sample::Index>(), text(6)), e2 in (any::<prop::sample::Index>(), any::<prop::sample::Index>(), text(6))) {
        let (f1, t1) = edit_on(&t, e1.0, e1.1);
        let (f2, t2) = edit_on(&t, e2.0, e2.1);
        let a = ChangeSet::replace(t.len(), f1, t1, &e1.2);
        let b = ChangeSet::replace(t.len(), f2, t2, &e2.2);
        let (a2, b2) = a.transform(&b);
        let x = b2.apply(&a.apply(&t).unwrap()).unwrap();
        let y = a2.apply(&b.apply(&t).unwrap()).unwrap();
        prop_assert_eq!(&x, &y);
        prop_assert!(x.contains(e1.2.as_str()) && x.contains(e2.2.as_str()));
        // The host-facing rebase and the editor's native merge agree.
        let theirs = b.apply(&t).unwrap();
        let moved = rebase(&t, &theirs, &a.to_edits()).unwrap();
        let (tr, after) = merge_native(&t, a.clone(), Some(theirs.clone()));
        let merged = tr.changes.apply(&t).unwrap();
        prop_assert_eq!(textdiff::apply(&theirs, &moved), merged.clone());
        prop_assert_eq!(after.apply(&a.apply(&t).unwrap()).unwrap(), merged);
    }

    /// The editor's DOM text must always equal the Markdown source.
    #[test]
    fn rendered_lines_keep_the_source_text(t in text(160)) {
        let lines: Vec<&str> = t.split('\n').collect();
        let blocks = syntax::classify(&lines);
        prop_assert_eq!(blocks.len(), lines.len());
        for (line, block) in lines.iter().zip(&blocks) {
            let styled = syntax::style_line(line, block, &|t: &str| t.len().is_multiple_of(2));
            prop_assert_eq!(styled.flags.len(), line.len());
            let html = syntax::line_html(line, &styled);
            prop_assert_eq!(text_of(&html), *line);
        }
    }

    #[test]
    fn table_keys_land_on_char_boundaries(t in prop_oneof![text(120), lines_text(12)], pick in any::<prop::sample::Index>(), back in any::<bool>()) {
        let b = boundaries(&t);
        let offset = b[pick.index(b.len())];
        for k in [syntax::table_tab(&t, offset, back), syntax::table_enter(&t, offset)].into_iter().flatten() {
            match k {
                TableKey::Move(o) => prop_assert!(t.is_char_boundary(o)),
                TableKey::Edit { from, to, insert, caret } => {
                    prop_assert!(from <= to && t.is_char_boundary(from) && t.is_char_boundary(to));
                    let mut after = t.clone();
                    after.replace_range(from..to, &insert);
                    prop_assert!(after.is_char_boundary(caret));
                }
            }
        }
    }

    #[test]
    fn toggling_a_task_only_flips_its_box(line in text(60)) {
        if let Some(toggled) = syntax::toggle_task(&line) {
            prop_assert_eq!(toggled.chars().count(), line.chars().count());
            let changed = line.chars().zip(toggled.chars()).filter(|(a, b)| a != b).count();
            prop_assert_eq!(changed, 1);
        }
    }

    /// Commands on any text and selection keep the text and the selection on
    /// character boundaries.
    #[test]
    fn commands_never_split_characters(t in prop_oneof![text(80), lines_text(10), colored_text()], a in any::<prop::sample::Index>(), b in any::<prop::sample::Index>(), which in 0usize..30) {
        use commands::Command::*;
        let (x, y) = edit_on(&t, a, b);
        let mut st = EditorState::new(t);
        st.set_selection(Selection::new(x, y));
        let cmds = [
            Bold, Italic, Strike, Highlight, Code, CodeBlock, Link, Heading(1), Heading(0), Bullet,
            Numbered, Task, Quote, Rule, Table, Indent, Outdent, TextColor(Some(Color::Red)),
            TextColor(None), Background(Some(Color::Blue)), Background(None),
            Callout(callout::Kind::Tip), Callout(callout::Kind::Note),
        ];
        let tr = match which.checked_sub(cmds.len()) {
            None => commands::command(&st, cmds[which]),
            Some(0) => commands::newline(&st),
            Some(1) => commands::delete_backward(&st, None),
            Some(2) => commands::delete_forward(&st, None),
            Some(3) => commands::tab(&st, false),
            Some(4) => commands::tab(&st, true),
            Some(5) => commands::toggle_task(&st, st.doc().line_of(x)),
            Some(_) => commands::type_text(&st, x, y, "é"),
        };
        if let Some(tr) = tr {
            let applied = st.apply(tr);
            prop_assert!(st.text().is_char_boundary(applied.selection.anchor));
            prop_assert!(st.text().is_char_boundary(applied.selection.head));
            let lines: Vec<&str> = st.text().split('\n').collect();
            prop_assert_eq!(st.blocks().to_vec(), syntax::classify(&lines));
        }
    }

    /// A color changes only tags, never what a line shows or how its lines
    /// are read, and gives the selected text that can have colors the color
    /// asked for (or none).
    #[test]
    fn colors_change_only_tags_and_color_the_selection(
        t in colored_text(),
        a in any::<prop::sample::Index>(),
        b in any::<prop::sample::Index>(),
        kind in prop::sample::select(&[Kind::Text, Kind::Background][..]),
        color in prop::option::of(prop::sample::select(&Color::ALL[..])),
    ) {
        let (x, y) = edit_on(&t, a, b);
        check_colors(&t, x, y, kind, color)?;
    }

    /// Whatever goes in, a browser reads only allowed tags with allowed
    /// attributes, and text, from what comes out (no comments, doctypes or
    /// anything that switches it into raw text), and sanitizing that again
    /// changes nothing.
    #[test]
    fn sanitized_html_has_only_allowed_markup(src in html_soup()) {
        use html5ever::tokenizer::Token::*;
        let out = sanitize(&src);
        for t in tokens(&out) {
            match t {
                TagToken(tag) => {
                    prop_assert!(html::is_allowed(&tag.name, None), "{} in {:?}", &*tag.name, out);
                    for a in &tag.attrs {
                        let key: &str = &a.name.local;
                        prop_assert!(html::is_allowed(&tag.name, Some(key)), "{} in {:?}", key, out);
                    }
                }
                CommentToken(_) | DoctypeToken(_) | NullCharacterToken => {
                    prop_assert!(false, "{:?}", out)
                }
                CharacterTokens(_) | EOFToken | ParseError(_) => {}
            }
        }
        prop_assert_eq!(sanitize(&out), out);
    }

    /// A line the view doesn't redraw after an edit renders as before: same
    /// text, block and HTML preview (an HTML block's preview, on its last
    /// line, shows lines above it).
    #[test]
    fn lines_not_redrawn_render_as_before(
        t in lines_text(24),
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<prop::sample::Index>(), prop_oneof![lines_text(3), text(6)]), 1..6),
    ) {
        let mut st = EditorState::new(t);
        let render = |st: &EditorState, i: usize| {
            (st.doc().line(i).to_string(), st.block(i).clone(), st.html_source(i))
        };
        for (a, b, ins) in edits {
            let before: Vec<_> = (0..st.doc().line_count()).map(|i| render(&st, i)).collect();
            let (from, to) = edit_on(st.text(), a, b);
            let change = ChangeSet::replace(st.doc().len(), from, to, &ins);
            let applied = st.apply(Transaction::new(change, Origin::Input));
            let mut shift = 0isize;
            let mut splices = applied.splices.iter().peekable();
            for i in 0..st.doc().line_count() {
                while let Some(sp) = splices.next_if(|sp| sp.new_start + sp.new <= i && !sp.new_range().contains(&i)) {
                    shift += sp.new as isize - sp.old as isize;
                }
                let spliced = applied.splices.iter().any(|sp| sp.new_range().contains(&i));
                let redrawn = applied.redraw.iter().any(|r| r.contains(&i));
                if !spliced && !redrawn {
                    let old = (i as isize - shift) as usize;
                    prop_assert_eq!(&render(&st, i), &before[old], "line {}", i);
                }
            }
        }
    }
}
