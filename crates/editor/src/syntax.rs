//! Line-oriented Markdown styling for the live editor.
//!
//! Every character of the source is rendered (so DOM text always equals the
//! Markdown source and caret mapping stays exact); syntax characters get the
//! `mk` class, which CSS hides on lines the caret is not on. That gives an
//! Obsidian-style live preview without ever replacing text with widgets.
//!
//! Tables work the same way: each row is a line whose cells are wrapped in
//! spans that CSS lays out as table rows and cells, so columns line up while
//! the text stays the Markdown source.
//!
//! Block classification is a state machine over lines ([`step`]): a line's
//! block depends only on the state the lines above left ([`LineState`]), the
//! line itself and the next line (a table header needs its delimiter row).
//! That is what lets [`crate::decorations`] re-classify only the lines around
//! an edit.

use std::borrow::Cow;
use std::rc::Rc;

use crate::callout::{self, Kind};
use crate::code::{self, Carry, FenceInfo, Indent};
use crate::color::{Color, Colors};
use crate::html;
use crate::math;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Blank,
    Paragraph,
    Heading(u8),
    Quote,
    /// A list item, and how deeply it nests in the items above it (0 at
    /// the top): its bullet shows it.
    List {
        ordered: bool,
        task: Option<bool>,
        depth: u8,
    },
    /// A code fence: the opening one (with the block's options) or the
    /// closing one.
    Fence {
        info: Rc<FenceInfo>,
        open: bool,
    },
    /// A line of code: what the line above left open for highlighting,
    /// whether the fence's `hl` option highlights it, and its indentation
    /// guides (how many, the step in columns).
    Code {
        info: Rc<FenceInfo>,
        carry: Carry,
        hl: bool,
        guides: (u8, u8),
    },
    Hr,
    /// A line that continues the list item or quote (`quote`) above it
    /// without starting a block of its own: Markdown folds such "lazy
    /// continuation lines" into the item or quote — even when they look
    /// like a table.
    Lazy {
        quote: bool,
    },
    /// A line of a callout ([`crate::callout`]).
    Callout(CalloutLine),
    /// A row of a GFM table (header, delimiter row, body); `align` holds the
    /// alignment of every column, from the delimiter row, and `widths` their
    /// widths, from the widths line above the table ([`column_widths`]).
    Table {
        row: Row,
        align: Vec<Align>,
        widths: Vec<Option<u16>>,
    },
    /// Lines starting with `|` that don't form a table (no delimiter row).
    PipeText,
    FrontmatterFence,
    Frontmatter,
    /// A line of a raw HTML block; `last` on its last line, which shows
    /// the block's rendered preview.
    Html {
        kind: html::BlockKind,
        last: bool,
    },
    /// A line of a block of display math ([`math`]): `open` on the line
    /// with the opening `$$`, `close` on the one with the closing `$$`,
    /// which shows the formula.
    Math {
        open: bool,
        close: bool,
    },
}

/// Where a line is in a callout: a block quote whose first line is
/// `> [!type] Title`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalloutLine {
    pub kind: Kind,
    /// The callout this one is nested in, if any.
    pub outer: Option<Kind>,
    /// Its first line, with the type and the title.
    pub title: bool,
    /// A line without quote markers that continues the text above it
    /// (Markdown's lazy continuation).
    pub lazy: bool,
    /// Its last line.
    pub last: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Header,
    Delimiter,
    Body,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    None,
    Left,
    Center,
    Right,
}

impl Align {
    fn class(self) -> &'static str {
        match self {
            Align::None | Align::Left => "td",
            Align::Center => "td ac",
            Align::Right => "td ar",
        }
    }
}

impl Block {
    pub fn class(&self) -> Cow<'static, str> {
        if let Block::Code { info, hl, .. } = self {
            let mut c = String::from("ln code");
            if *hl {
                c.push_str(" chl");
            }
            if !info.numbers {
                c.push_str(" nonum");
            }
            match info.wrap {
                Some(true) => c.push_str(" wrap"),
                Some(false) => c.push_str(" nowrap"),
                None => {}
            }
            if crate::diagram::is_diagram(&info.lang) {
                c.push_str(" mmd");
            }
            return Cow::Owned(c);
        }
        // A diagram's fences (its lines fold to the drawing).
        if let Block::Fence { info, open } = self
            && crate::diagram::is_diagram(&info.lang)
        {
            return Cow::Borrowed(match (open, info.has_head()) {
                (false, _) => "ln fence fc mmd",
                (true, true) => "ln fence fo head mmd",
                (true, false) => "ln fence fo mmd",
            });
        }
        if let Block::Callout(c) = self {
            let mut s = String::from("ln quote callout ");
            s.push_str(c.kind.class());
            for (on, class) in [(c.title, " cot"), (c.lazy, " lazy"), (c.last, " cob")] {
                if on {
                    s.push_str(class);
                }
            }
            if let Some(o) = c.outer {
                s.push_str(" nest ");
                s.push_str(o.outer_class());
            }
            return Cow::Owned(s);
        }
        // Bullets by depth, as browsers draw nested lists (the reading
        // view): •, ◦ (`lv1`), then ▪ (`lv2`) further in.
        if let Block::List {
            ordered: false,
            task: None,
            depth: depth @ 1..,
        } = self
        {
            return Cow::Borrowed(if *depth == 1 {
                "ln li lv1"
            } else {
                "ln li lv2"
            });
        }
        Cow::Borrowed(match self {
            Block::Blank => "ln blank",
            Block::Paragraph => "ln",
            Block::Heading(1) => "ln h1",
            Block::Heading(2) => "ln h2",
            Block::Heading(3) => "ln h3",
            Block::Heading(4) => "ln h4",
            Block::Heading(5) => "ln h5",
            Block::Heading(_) => "ln h6",
            Block::Quote => "ln quote",
            Block::List {
                task: Some(true), ..
            } => "ln li task done",
            Block::List {
                task: Some(false), ..
            } => "ln li task",
            Block::List { ordered: true, .. } => "ln li ol",
            Block::List { .. } => "ln li",
            Block::Fence { open: false, .. } => "ln fence fc",
            Block::Fence { info, .. } if info.has_head() => "ln fence fo head",
            Block::Fence { .. } => "ln fence fo",
            Block::Code { .. } => "ln code",
            Block::Hr => "ln hr",
            Block::Lazy { quote: false } => "ln lazy",
            Block::Lazy { quote: true } => "ln quote lazy",
            Block::Table {
                row: Row::Header, ..
            } => "ln table th",
            Block::Table {
                row: Row::Delimiter,
                ..
            } => "ln table tdl",
            Block::Table { row: Row::Body, .. } => "ln table",
            Block::PipeText => "ln pipes",
            Block::FrontmatterFence => "ln fm fmf",
            Block::Frontmatter => "ln fm",
            Block::Html { .. } => "ln html",
            Block::Math { close: true, .. } => "ln math mc",
            Block::Math { open: true, .. } => "ln math mo",
            Block::Math { .. } => "ln math",
            Block::Callout(_) => "ln quote callout",
        })
    }
}

fn fence_of(line: &str) -> Option<(&'static str, &str)> {
    let t = line.trim_start();
    if line.len() - t.len() > 3 {
        return None;
    }
    for f in ["```", "~~~"] {
        if let Some(rest) = t.strip_prefix(f) {
            let ticks = f.chars().next().unwrap();
            let rest = rest.trim_start_matches(ticks);
            return Some((f, rest.trim()));
        }
    }
    None
}

fn is_hr(line: &str) -> bool {
    let t: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    t.len() >= 3
        && (t.chars().all(|c| c == '-')
            || t.chars().all(|c| c == '*')
            || t.chars().all(|c| c == '_'))
}

/// `(indent_bytes, marker_len_incl_space, ordered)` for list items.
pub fn list_marker(line: &str) -> Option<(usize, usize, bool)> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[indent..];
    let b = rest.as_bytes();
    if b.len() >= 2 && matches!(b[0], b'-' | b'*' | b'+') && b[1] == b' ' {
        return Some((indent, 2, false));
    }
    let digits = rest.bytes().take_while(|c| c.is_ascii_digit()).count();
    if (1..=9).contains(&digits)
        && b.len() > digits + 1
        && matches!(b[digits], b'.' | b')')
        && b[digits + 1] == b' '
    {
        return Some((indent, digits + 2, true));
    }
    None
}

/// How wide `indent` (spaces and tabs) shows: a tab goes to the next
/// multiple of four columns.
pub fn columns(indent: &str) -> usize {
    indent
        .chars()
        .fold(0, |c, ch| if ch == '\t' { c / 4 * 4 + 4 } else { c + 1 })
}

/// An item indented by `col` columns under the open `items` (their
/// columns, outermost first): it nests in those indented less, and closes
/// the others. The items open after it, and its depth.
pub fn nest(items: &[usize], col: usize) -> (Vec<usize>, u8) {
    let mut open: Vec<usize> = items.iter().copied().take_while(|&c| c < col).collect();
    let depth = open.len().min(u8::MAX as usize) as u8;
    open.push(col);
    (open, depth)
}

/// `Some(checked)` if the list item text starts with a task box.
pub fn task_box(after_marker: &str) -> Option<bool> {
    let b = after_marker.as_bytes();
    if b.len() >= 3 && b[0] == b'[' && b[2] == b']' && (b.len() == 3 || b[3] == b' ') {
        match b[1] {
            b' ' => Some(false),
            b'x' | b'X' => Some(true),
            _ => None,
        }
    } else {
        None
    }
}

/// The line with its task box ticked or unticked: the box right after the
/// list marker (also inside block quotes), never a `[ ]` later in the text.
/// `None` if the line is not a task item.
pub fn toggle_task(line: &str) -> Option<String> {
    let mut p = 0;
    // Block quote markers: up to three spaces, `>`, an optional space.
    loop {
        let rest = &line[p..];
        let sp = rest.len() - rest.trim_start_matches(' ').len();
        if sp > 3 || !rest[sp..].starts_with('>') {
            break;
        }
        p += sp + 1;
        if line[p..].starts_with(' ') {
            p += 1;
        }
    }
    let (indent, mlen, _) = list_marker(&line[p..])?;
    let at = p + indent + mlen;
    let checked = task_box(&line[at..])?;
    let mut out = line.to_string();
    out.replace_range(at + 1..at + 2, if checked { " " } else { "x" });
    Some(out)
}

/// Byte offsets of the `|` that separate table cells (escaped `\|` don't).
pub fn table_pipes(line: &str) -> Vec<usize> {
    let b = line.as_bytes();
    (0..b.len())
        .filter(|&i| b[i] == b'|' && (i == 0 || b[i - 1] != b'\\'))
        .collect()
}

/// Byte ranges of a table row's cells, each starting at its leading `|`; the
/// first also covers leading whitespace (and starts without a pipe in a row
/// written without outer pipes, `a | b`) and the last any trailing `|`.
pub fn table_cells(line: &str) -> Vec<(usize, usize)> {
    let pipes = table_pipes(line);
    if pipes.is_empty() {
        return vec![];
    }
    let lead = pipes[0] == line.len() - line.trim_start().len();
    let mut seps = pipes[usize::from(lead)..].to_vec();
    if seps
        .last()
        .is_some_and(|&l| line[l + 1..].trim().is_empty())
    {
        seps.pop();
    }
    let mut cells = Vec::with_capacity(seps.len() + 1);
    let mut start = 0;
    for s in seps {
        cells.push((start, s));
        start = s;
    }
    cells.push((start, line.len()));
    cells
}

/// Text of each cell of a table row (trimmed, without the pipes).
pub fn table_cell_texts(line: &str) -> Vec<&str> {
    table_cells(line)
        .into_iter()
        .map(|(a, b)| {
            let c = line[a..b].trim();
            let c = c.strip_prefix('|').unwrap_or(c);
            let c = if c.ends_with('|') && !c.ends_with("\\|") {
                &c[..c.len() - 1]
            } else {
                c
            };
            c.trim()
        })
        .collect()
}

/// Column alignments if `line` is a table delimiter row (`| --- | :-: |`).
fn delimiter_row(line: &str) -> Option<Vec<Align>> {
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
                (true, true) => Align::Center,
                (false, true) => Align::Right,
                (true, false) => Align::Left,
                (false, false) => Align::None,
            })
        })
        .collect()
}

/// The narrowest and the widest a table's column can be set to, in pixels:
/// no column disappears, none takes the page away. (Nor is a column ever
/// narrower than its longest word: CSS.)
pub const MIN_COLUMN: u16 = 32;
pub const MAX_COLUMN: u16 = 1200;
/// The most columns a widths line sets.
const MAX_COLUMNS: usize = 64;

/// The column widths a table's widths line sets: the line right above its
/// header, `<!-- widths: 120 auto 300 -->`, each a width in pixels or `auto`
/// (as wide as its text, as is any column past the last). Read strictly, as
/// a note is other people's text: only whole numbers (clamped to
/// [`MIN_COLUMN`]`..=`[`MAX_COLUMN`]), which the app writes into the page
/// itself, and `auto`; with anything else it isn't a widths line.
pub fn column_widths(line: &str) -> Option<Vec<Option<u16>>> {
    let body = line
        .strip_prefix("<!--")?
        .trim_end()
        .strip_suffix("-->")?
        .trim_start()
        .strip_prefix("widths:")?;
    let mut out = Vec::new();
    for t in body.split_ascii_whitespace() {
        if out.len() == MAX_COLUMNS {
            return None;
        }
        out.push(match t {
            "auto" => None,
            t if t.len() <= 4 && t.bytes().all(|b| b.is_ascii_digit()) => {
                Some(t.parse::<u16>().ok()?.clamp(MIN_COLUMN, MAX_COLUMN))
            }
            _ => return None,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// The widths line for `widths` ([`column_widths`]); `None` when every
/// column is as wide as its text.
pub fn widths_line(widths: &[Option<u16>]) -> Option<String> {
    if widths.iter().all(Option::is_none) {
        return None;
    }
    let mut line = String::from("<!-- widths:");
    for w in widths {
        line.push(' ');
        match w {
            Some(w) => line.push_str(&(*w).clamp(MIN_COLUMN, MAX_COLUMN).to_string()),
            None => line.push_str("auto"),
        }
    }
    line.push_str(" -->");
    Some(line)
}

/// The change that makes column `column` of the table that line `row` is
/// in `width` pixels wide (`None`: as wide as its text again), in its
/// widths line: where in the text, and what goes there. `None` when there
/// is nothing to change.
pub fn column_width_edit(
    doc: Doc,
    row: usize,
    column: usize,
    width: Option<u16>,
) -> Option<(usize, usize, String)> {
    let mut h = row;
    let (align, widths) = loop {
        match doc.blocks.get(h)? {
            Block::Table {
                row: Row::Header,
                align,
                widths,
            } => break (align, widths),
            Block::Table { .. } if h > 0 => h -= 1,
            _ => return None,
        }
    };
    if column >= align.len() {
        return None;
    }
    let mut new: Vec<Option<u16>> = (0..align.len())
        .map(|k| widths.get(k).copied().flatten())
        .collect();
    new[column] = width.map(|w| w.clamp(MIN_COLUMN, MAX_COLUMN));
    let header = doc.starts[h];
    // The table's widths line, if it took widths from one (a line that
    // only looks like one, such as the end of a longer comment, isn't).
    let above = (h > 0 && !widths.is_empty()).then(|| doc.starts[h - 1]);
    match (above, widths_line(&new)) {
        (Some(a), Some(line)) => {
            let old = doc.line(h - 1);
            (old != line).then(|| (a, a + old.len(), line))
        }
        (Some(a), None) => Some((a, header, String::new())),
        (None, Some(line)) => Some((header, header, line + "\n")),
        (None, None) => None,
    }
}

fn is_table_line(line: &str) -> bool {
    line.trim_start().starts_with('|')
}

/// A line that continues a table: starts with `|`, or — as GFM allows rows
/// without outer pipes — has a cell separator and doesn't start another block.
fn continues_table(line: &str) -> bool {
    is_table_line(line)
        || (!table_pipes(line).is_empty()
            && !line.trim().is_empty()
            && notekpr_core::markdown::heading(line).is_none()
            && !line.trim_start().starts_with('>')
            && list_marker(line).is_none())
}

/// Column alignments if `line` starts a table: a header row followed by a
/// delimiter row with as many cells. Without outer pipes both rows need a
/// `|` (otherwise `text` + `---` is a setext heading).
fn table_start(line: &str, next: Option<&str>) -> Option<Vec<Align>> {
    let next = next?;
    if !is_table_line(line) && (table_pipes(line).is_empty() || table_pipes(next).is_empty()) {
        return None;
    }
    delimiter_row(next).filter(|a| a.len() == table_cell_texts(line).len())
}

/// What the lines above a line leave open, as far as classifying it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineState {
    /// The first line of the note: front matter may start here.
    Start,
    Normal,
    Frontmatter,
    /// Inside a code block: its fence and options, how many lines of it are
    /// above (counted only when lines are highlighted, so that typing in a
    /// block re-classifies no further than usual), what the line above left
    /// open and the state of the indentation guides.
    Fence {
        fence: &'static str,
        info: Rc<FenceInfo>,
        n: u32,
        carry: Carry,
        indent: Indent,
    },
    /// The line after a table header: its delimiter row.
    TableDelimiter {
        align: Vec<Align>,
        widths: Vec<Option<u16>>,
    },
    TableBody {
        align: Vec<Align>,
        widths: Vec<Option<u16>>,
    },
    /// After a table's widths line ([`column_widths`]): the table that
    /// starts right under it takes them.
    Widths(Vec<Option<u16>>),
    PipeText,
    /// In a list, after an item or a blank line: the columns its open
    /// items are indented by, the outermost first (an item nests in those
    /// indented less), and whether the line above was an item's text, which
    /// lines that start no block of their own continue ([`Block::Lazy`]).
    List {
        items: Vec<usize>,
        para: bool,
    },
    /// After a line of a block quote.
    Quote(Quotes),
    /// After a line of a paragraph, which some blocks can't interrupt.
    Para,
    /// Inside an HTML block.
    Html(html::BlockKind),
    /// Inside a block of display math, and the state to go on with after
    /// it (the paragraph or list it is part of).
    Math(Box<LineState>),
}

/// The block quotes open after a line of one: how deeply they nest, the
/// callouts among them, and whether the line ended in text that a line
/// without quote markers continues (Markdown's lazy continuation).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Quotes {
    depth: usize,
    /// The open callouts, outermost first: the depth of each one's quote,
    /// and its look.
    callouts: Vec<(usize, Kind)>,
    para: bool,
}

/// The block quote markers at the start of `line` (`> `, `> > `, `>>`, after
/// any indentation): how many, and where the text after them starts.
pub fn quote_prefix(line: &str) -> (usize, usize) {
    let rest = line.trim_start().trim_start_matches(['>', ' ', '\t']);
    let end = line.len() - rest.len();
    (line[..end].matches('>').count(), end)
}

/// `line` after the block quotes `q` (none: the default): its block and the
/// quotes open after it, or `None` if it ends them. A line with fewer
/// markers than the quotes are deep continues the deeper ones only lazily;
/// a line with more starts new ones, and the innermost new one is a
/// callout if its first line names a type. `last` isn't known here.
fn quote_line(q: &Quotes, line: &str) -> Option<(Block, Quotes)> {
    let callout = |q: &Quotes, title: bool, lazy: bool| match q.callouts.split_last() {
        Some((&(_, kind), outer)) => Block::Callout(CalloutLine {
            kind,
            outer: outer.last().map(|o| o.1),
            title,
            lazy,
            last: false,
        }),
        None if lazy => Block::Lazy { quote: true },
        None => Block::Quote,
    };
    if !line.trim_start().starts_with('>') {
        return (q.para && continues_lazily(line)).then(|| (callout(q, false, true), q.clone()));
    }
    let (k, at) = quote_prefix(line);
    let text = &line[at..];
    let mut after = q.clone();
    if k < q.depth && !(q.para && continues_lazily(text)) {
        after.depth = k;
        after.callouts.retain(|&(d, _)| d <= k);
    }
    let mut title = false;
    if k > after.depth {
        after.depth = k;
        if let Some(h) = callout::header(text) {
            after.callouts.push((k, h.kind));
            title = true;
        }
    }
    after.para = !text.trim().is_empty();
    Some((callout(&after, title, false), after))
}

/// [`quote_line`] with the state for the next line, and whether a callout
/// line is its callout's last (the next line isn't in it).
fn quote_step(q: &Quotes, line: &str, next: Option<&str>) -> Option<(Block, LineState)> {
    let (mut block, after) = quote_line(q, line)?;
    if let Block::Callout(c) = &mut block {
        let n = after.callouts.len();
        c.last = next
            .and_then(|l| quote_line(&after, l))
            .is_none_or(|(_, q)| q.callouts.len() < n);
    }
    Some((block, LineState::Quote(after)))
}

/// Classify `line` given the state the lines above left and the line after
/// it: its block, and the state for the next line.
pub fn step(state: &LineState, line: &str, next: Option<&str>) -> (Block, LineState) {
    match state {
        LineState::Start if line.trim_end() == "---" => {
            (Block::FrontmatterFence, LineState::Frontmatter)
        }
        LineState::Frontmatter => {
            if line.trim_end() == "---" || line.trim_end() == "..." {
                (Block::FrontmatterFence, LineState::Normal)
            } else {
                (Block::Frontmatter, LineState::Frontmatter)
            }
        }
        LineState::Fence {
            fence,
            info,
            n,
            carry,
            indent,
        } => {
            if let Some((g, rest)) = fence_of(line)
                && g == *fence
                && rest.is_empty()
            {
                let info = info.clone();
                (Block::Fence { info, open: false }, LineState::Normal)
            } else {
                let hl = !info.hl.is_empty();
                let (guides, indent) = indent.line(line, next);
                let block = Block::Code {
                    info: info.clone(),
                    carry: *carry,
                    hl: hl && info.highlighted(n + 1),
                    guides: if info.guides { guides } else { (0, 0) },
                };
                let next = LineState::Fence {
                    fence,
                    info: info.clone(),
                    n: if hl { n + 1 } else { 0 },
                    carry: code::carry_after(line, &info.lang, *carry),
                    indent,
                };
                (block, next)
            }
        }
        LineState::TableDelimiter { align, widths } => (
            Block::Table {
                row: Row::Delimiter,
                align: align.clone(),
                widths: widths.clone(),
            },
            LineState::TableBody {
                align: align.clone(),
                widths: widths.clone(),
            },
        ),
        LineState::TableBody { align, widths } if continues_table(line) => (
            Block::Table {
                row: Row::Body,
                align: align.clone(),
                widths: widths.clone(),
            },
            state.clone(),
        ),
        LineState::Widths(w) => match normal_line(line, next, false, &[]) {
            (Block::Table { row, align, .. }, LineState::TableDelimiter { .. }) => (
                Block::Table {
                    row,
                    align: align.clone(),
                    widths: w.clone(),
                },
                LineState::TableDelimiter {
                    align,
                    widths: w.clone(),
                },
            ),
            other => other,
        },
        LineState::PipeText if is_table_line(line) => (Block::PipeText, LineState::PipeText),
        LineState::Math(after) => math_line(after, line, next),
        // Display math in a list item (a paragraph of it).
        LineState::List { items, .. } if math::opens_block(line) => (
            Block::Math {
                open: true,
                close: false,
            },
            LineState::Math(Box::new(LineState::List {
                items: items.clone(),
                para: true,
            })),
        ),
        LineState::List { para: true, .. } if continues_lazily(line) => {
            (Block::Lazy { quote: false }, state.clone())
        }
        // A blank line keeps the list open: an item after it nests as it
        // would without.
        LineState::List { items, .. } if line.trim().is_empty() => (
            Block::Blank,
            LineState::List {
                items: items.clone(),
                para: false,
            },
        ),
        LineState::List { items, .. } => normal_line(line, next, false, items),
        LineState::Quote(q) => {
            quote_step(q, line, next).unwrap_or_else(|| normal_line(line, next, false, &[]))
        }
        LineState::Html(kind) => html_line(*kind, line, next),
        LineState::Para | LineState::PipeText => normal_line(line, next, true, &[]),
        _ => normal_line(line, next, false, &[]),
    }
}

/// A line of an HTML block of `kind` (its first or a later one).
fn html_line(kind: html::BlockKind, line: &str, next: Option<&str>) -> (Block, LineState) {
    let last = match next {
        None => true,
        Some(next) if kind.ends_at_blank() => next.trim().is_empty(),
        Some(_) => kind.ends_on(line),
    };
    let state = if last {
        LineState::Normal
    } else {
        LineState::Html(kind)
    };
    (Block::Html { kind, last }, state)
}

/// A line inside a block of display math: it closes the block if it has
/// the closing `$$`. The math is part of a paragraph: what ends that ends a
/// block that never closed — a blank line, or a line that starts a block
/// of its own (a heading, a list item, …), which is read as if the block
/// weren't there.
fn math_line(after: &LineState, line: &str, next: Option<&str>) -> (Block, LineState) {
    if line.trim().is_empty() {
        let state = match after {
            LineState::List { items, .. } => LineState::List {
                items: items.clone(),
                para: false,
            },
            _ => LineState::Normal,
        };
        return (Block::Blank, state);
    }
    if !continues_lazily(line) {
        return step(after, line, next);
    }
    let close = math::closing(line).is_some();
    let state = if close {
        after.clone()
    } else {
        LineState::Math(Box::new(after.clone()))
    };
    (Block::Math { open: false, close }, state)
}

/// Whether `line`, after a list item or quote with text, continues it: it is
/// not blank and starts no block that ends a paragraph (a heading, fence,
/// rule, quote or list item). A table can't start there.
fn continues_lazily(line: &str) -> bool {
    let t = line.trim_start();
    !t.is_empty()
        && fence_of(line).is_none()
        && notekpr_core::markdown::heading(line).is_none()
        && !(is_hr(line) && !t.starts_with("- "))
        && !t.starts_with('>')
        && list_marker(line).is_none()
        && !html::BlockKind::start(line).is_some_and(html::BlockKind::interrupts_paragraph)
}

/// A line that no open block claims; `para`: it comes right after a line
/// of a paragraph; `items`: the list items open above
/// ([`LineState::List`]).
fn normal_line(line: &str, next: Option<&str>, para: bool, items: &[usize]) -> (Block, LineState) {
    let normal = |b| (b, LineState::Normal);
    if let Some((fence, info)) = fence_of(line) {
        let info = Rc::new(FenceInfo::parse(info));
        return (
            Block::Fence {
                info: info.clone(),
                open: true,
            },
            LineState::Fence {
                fence,
                info,
                n: 0,
                carry: Carry::None,
                indent: Indent::default(),
            },
        );
    }
    if line.trim().is_empty() {
        normal(Block::Blank)
    } else if let Some((lvl, _)) = notekpr_core::markdown::heading(line) {
        normal(Block::Heading(lvl))
    } else if is_hr(line) && !line.trim_start().starts_with("- ") {
        normal(Block::Hr)
    } else if line.trim_start().starts_with('>')
        && let Some(quote) = quote_step(&Quotes::default(), line, next)
    {
        quote
    } else if let Some((indent, len, ordered)) = list_marker(line) {
        let (items, depth) = nest(items, columns(&line[..indent]));
        let block = Block::List {
            ordered,
            task: task_box(&line[indent + len..]),
            depth,
        };
        let para = !line[indent + len..].trim().is_empty();
        (block, LineState::List { items, para })
    } else if let Some(kind) =
        html::BlockKind::start(line).filter(|k| !para || k.interrupts_paragraph())
    {
        let (block, state) = html_line(kind, line, next);
        // A table's widths line, a comment of its own.
        match column_widths(line) {
            Some(w) if block == (Block::Html { kind, last: true }) => (block, LineState::Widths(w)),
            _ => (block, state),
        }
    } else if math::opens_block(line) {
        (
            Block::Math {
                open: true,
                close: false,
            },
            LineState::Math(Box::new(LineState::Para)),
        )
    } else if let Some(align) = table_start(line, next) {
        // A table: this header, its delimiter row, and the rows that follow.
        (
            Block::Table {
                row: Row::Header,
                align: align.clone(),
                widths: vec![],
            },
            LineState::TableDelimiter {
                align,
                widths: vec![],
            },
        )
    } else if is_table_line(line) {
        // `|` lines that are not a table.
        (Block::PipeText, LineState::PipeText)
    } else {
        (Block::Paragraph, LineState::Para)
    }
}

/// What Enter or Tab does inside a table.
#[derive(Debug, PartialEq, Eq)]
pub enum TableKey {
    Move(usize),
    Edit {
        from: usize,
        to: usize,
        insert: String,
        caret: usize,
    },
}

/// A classified document: the text, where its lines start and their blocks
/// (the editor keeps these up to date; [`Doc::classify`] computes them).
#[derive(Clone, Copy)]
pub struct Doc<'a> {
    pub text: &'a str,
    pub starts: &'a [usize],
    pub blocks: &'a [Block],
}

/// Owned line starts and blocks for a [`Doc`] built from plain text.
pub struct Classified {
    starts: Vec<usize>,
    blocks: Vec<Block>,
}

impl Classified {
    pub fn doc<'a>(&'a self, text: &'a str) -> Doc<'a> {
        Doc {
            text,
            starts: &self.starts,
            blocks: &self.blocks,
        }
    }
}

impl<'a> Doc<'a> {
    /// Classify `text` from scratch.
    pub fn classify(text: &str) -> Classified {
        let lines: Vec<&str> = text.split('\n').collect();
        Classified {
            starts: std::iter::once(0)
                .chain(text.match_indices('\n').map(|(i, _)| i + 1))
                .collect(),
            blocks: classify(&lines),
        }
    }

    pub fn line_of(&self, offset: usize) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        }
    }

    pub fn line(&self, i: usize) -> &'a str {
        let s = self.starts[i];
        let e = self
            .starts
            .get(i + 1)
            .map(|e| e - 1)
            .unwrap_or(self.text.len());
        &self.text[s..e]
    }
}

struct TableCtx<'a> {
    doc: Doc<'a>,
    idx: usize,
}

impl<'a> TableCtx<'a> {
    fn line(&self, i: usize) -> &'a str {
        self.doc.line(i)
    }
}

/// The table row containing `offset`, if any.
fn table_ctx<'a>(doc: Doc<'a>, offset: usize) -> Option<TableCtx<'a>> {
    let idx = doc.line_of(offset);
    matches!(doc.blocks.get(idx), Some(Block::Table { .. })).then_some(TableCtx { doc, idx })
}

/// Caret position inside a cell: after its pipe and one space.
fn cell_caret(line: &str, (a, _): (usize, usize)) -> usize {
    let p = line[a..].find('|').map(|x| a + x + 1).unwrap_or(a);
    if line[p..].starts_with(' ') { p + 1 } else { p }
}

fn new_row(cols: usize) -> String {
    format!("\n|{}", "  |".repeat(cols.max(1)))
}

/// Enter in a table: add an empty row below (below the delimiter row when on
/// the header) and move into its first cell. On an empty row, end the table:
/// the row becomes a blank line (Markdown would otherwise continue the table
/// with the next line) and the caret moves below it.
pub fn table_enter(text: &str, offset: usize) -> Option<TableKey> {
    table_enter_in(Doc::classify(text).doc(text), offset)
}

/// [`table_enter`] on an already classified document.
pub fn table_enter_in(doc: Doc, offset: usize) -> Option<TableKey> {
    let c = table_ctx(doc, offset)?;
    let Block::Table { row, align, .. } = &c.doc.blocks[c.idx] else {
        return None;
    };
    let (ls, line) = (c.doc.starts[c.idx], c.line(c.idx));
    if *row == Row::Body && table_cell_texts(line).iter().all(|t| t.is_empty()) {
        return Some(TableKey::Edit {
            from: ls,
            to: ls + line.len(),
            insert: "\n".into(),
            caret: ls + 1,
        });
    }
    let after = if *row == Row::Header && c.idx + 1 < c.doc.starts.len() {
        c.idx + 1
    } else {
        c.idx
    };
    let at = c.doc.starts[after] + c.line(after).len();
    Some(TableKey::Edit {
        from: at,
        to: at,
        insert: new_row(align.len()),
        caret: at + 3,
    })
}

/// Tab / Shift+Tab in a table: next / previous cell, continuing on the next or
/// previous row. Tab in the last cell of the last row adds a row.
pub fn table_tab(text: &str, offset: usize, back: bool) -> Option<TableKey> {
    table_tab_in(Doc::classify(text).doc(text), offset, back)
}

/// [`table_tab`] on an already classified document.
pub fn table_tab_in(doc: Doc, offset: usize, back: bool) -> Option<TableKey> {
    let c = table_ctx(doc, offset)?;
    let Block::Table { align, .. } = &c.doc.blocks[c.idx] else {
        return None;
    };
    let (ls, line) = (c.doc.starts[c.idx], c.line(c.idx));
    let cells = table_cells(line);
    let rel = offset - ls;
    let k = cells
        .iter()
        .position(|&(a, b)| rel >= a && rel < b)
        .unwrap_or(cells.len().saturating_sub(1));
    let row_at = |i: usize| match c.doc.blocks.get(i) {
        Some(Block::Table { row, .. }) => Some(*row),
        _ => None,
    };
    let caret_in = |i: usize, last: bool| {
        let l = c.line(i);
        let cs = table_cells(l);
        let cell = if last { cs.last() } else { cs.first() };
        TableKey::Move(c.doc.starts[i] + cell.map(|&x| cell_caret(l, x)).unwrap_or(0))
    };
    if !back {
        if k + 1 < cells.len() {
            return Some(TableKey::Move(ls + cell_caret(line, cells[k + 1])));
        }
        let mut n = c.idx + 1;
        if row_at(n) == Some(Row::Delimiter) {
            n += 1;
        }
        if row_at(n) == Some(Row::Body) {
            return Some(caret_in(n, false));
        }
        let at = ls + line.len();
        return Some(TableKey::Edit {
            from: at,
            to: at,
            insert: new_row(align.len()),
            caret: at + 3,
        });
    }
    if k > 0 {
        return Some(TableKey::Move(ls + cell_caret(line, cells[k - 1])));
    }
    let mut p = c.idx.checked_sub(1)?;
    if row_at(p) == Some(Row::Delimiter) {
        p = p.checked_sub(1)?;
    }
    match row_at(p) {
        Some(Row::Header | Row::Body) => Some(caret_in(p, true)),
        _ => Some(TableKey::Move(offset)),
    }
}

/// The block of every line.
pub fn classify(lines: &[&str]) -> Vec<Block> {
    let mut out = Vec::with_capacity(lines.len());
    let mut state = LineState::Start;
    for (i, line) in lines.iter().enumerate() {
        let (b, next) = step(&state, line, lines.get(i + 1).copied());
        out.push(b);
        state = next;
    }
    out
}

// Per-byte style flags.
/// Style flags of a byte of a line.
pub type Flags = u64;

pub const MK: Flags = 1; // hideable syntax
pub const STRONG: Flags = 1 << 1;
pub const EM: Flags = 1 << 2;
pub const STRIKE: Flags = 1 << 3;
pub const HL: Flags = 1 << 4;
pub const CODE: Flags = 1 << 5;
pub const LINK: Flags = 1 << 6;
pub const URL: Flags = 1 << 7;
pub const WIKI: Flags = 1 << 8;
pub const BROKEN: Flags = 1 << 9;
pub const TAG: Flags = 1 << 10;
pub const TASK: Flags = 1 << 11;
pub const BULLET: Flags = 1 << 12;
pub const PIPE: Flags = 1 << 13;
pub const KW: Flags = 1 << 14;
pub const STR: Flags = 1 << 15;
pub const COMMENT: Flags = 1 << 16;
pub const NUM: Flags = 1 << 17;
pub const OLNUM: Flags = 1 << 18;
pub const HIDE_ALL: Flags = 1 << 19; // marker hidden even as part of a task item
pub const LANG: Flags = 1 << 20;
// Code tokens beyond keywords, strings, comments and numbers.
pub const FUNC: Flags = 1 << 21;
pub const TYPE: Flags = 1 << 22;
pub const CONST: Flags = 1 << 23;
pub const VAR: Flags = 1 << 24;
pub const PROP: Flags = 1 << 25;
pub const OP: Flags = 1 << 26;
pub const META: Flags = 1 << 27;
pub const INS: Flags = 1 << 28;
pub const DEL: Flags = 1 << 29;
pub const HTML: Flags = 1 << 30; // a raw HTML tag
const PROTECT: Flags = 1 << 31;
pub const UNDERLINE: Flags = 1 << 32;
pub const KBD: Flags = 1 << 33;
pub const SUB: Flags = 1 << 34;
pub const SUP: Flags = 1 << 35;
/// The text color, as a [`Color::code`] (0: none).
pub const FG: Flags = 0xf << FG_SHIFT;
/// The background color, likewise.
pub const BG: Flags = 0xf << BG_SHIFT;
const FG_SHIFT: u32 = 36;
const BG_SHIFT: u32 = 40;
/// A date (`@2026-10-23`): its source is hidden away from the caret, next to
/// a widget saying Today, Tomorrow, … or the date.
pub const DATE: Flags = 1 << 44;
/// The formula of inline math (its `$`s are [`MK`]).
pub const MATH: Flags = 1 << 45;
/// A line break (`<br>`): CSS breaks the line after it, also where the tag
/// itself is hidden (away from the caret).
pub const BRK: Flags = 1 << 46;

/// The colors in `flags`.
pub fn colors(flags: Flags) -> Colors {
    Colors {
        text: Color::from_code(((flags & FG) >> FG_SHIFT) as u8),
        background: Color::from_code(((flags & BG) >> BG_SHIFT) as u8),
    }
}

/// Color the bytes of `flags` that aren't colored yet (inner elements close
/// first, so they keep their own colors).
fn set_colors(flags: &mut [Flags], c: Colors) {
    for f in flags {
        if let Some(x) = c.text
            && *f & FG == 0
        {
            *f |= Flags::from(x.code()) << FG_SHIFT;
        }
        if let Some(x) = c.background
            && *f & BG == 0
        {
            *f |= Flags::from(x.code()) << BG_SHIFT;
        }
    }
}

pub fn classes(flags: Flags) -> String {
    let mut c = Vec::new();
    for (bit, name) in [
        (MK, "mk"),
        (STRONG, "b"),
        (EM, "i"),
        (STRIKE, "s"),
        (HL, "hl"),
        (CODE, "c"),
        (LINK, "a"),
        (URL, "u"),
        (WIKI, "wl"),
        (BROKEN, "wlb"),
        (TAG, "tg"),
        (TASK, "tk"),
        (BULLET, "bl"),
        (PIPE, "tp"),
        (KW, "kw"),
        (STR, "st"),
        (COMMENT, "cm"),
        (NUM, "nu"),
        (OLNUM, "on"),
        (HIDE_ALL, "hx"),
        (LANG, "lg"),
        (FUNC, "fn"),
        (TYPE, "ty"),
        (CONST, "co"),
        (VAR, "va"),
        (PROP, "pr"),
        (OP, "op"),
        (META, "me"),
        (INS, "ins"),
        (DEL, "del"),
        (HTML, "ht"),
        (UNDERLINE, "un"),
        (KBD, "kbd"),
        (SUB, "sub"),
        (SUP, "sup"),
        (DATE, "dt"),
        (MATH, "mth"),
        (BRK, "brk"),
    ] {
        if flags & bit != 0 {
            c.push(name);
        }
    }
    let colors = colors(flags).classes();
    if !colors.is_empty() {
        c.push(&colors);
    }
    c.join(" ")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Wiki(String),
    Url(String),
}

/// An inline HTML element opened and closed on a line (`<b>…</b>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element {
    /// Its opening and its closing tag (byte ranges in the line).
    pub open: (usize, usize),
    pub close: (usize, usize),
    /// The colors it gives its text.
    pub colors: Colors,
}

#[derive(Clone, Debug, Default)]
pub struct Styled {
    /// One entry per byte of the line.
    pub flags: Vec<Flags>,
    /// Clickable ranges (byte offsets in the line).
    pub links: Vec<(usize, usize, Target)>,
    /// An embed that fills the whole line (rendered as a preview widget: the
    /// picture, or a player for a video or audio).
    pub image: Option<String>,
    /// Table cells: byte range and CSS class (with the column's alignment).
    pub cells: Vec<(usize, usize, &'static str)>,
    /// A span of this class inside each cell, around its text (a table
    /// cell's text: CSS sizes it, so a column keeps a readable width).
    pub inner: Option<&'static str>,
    /// A span of this class around the whole line (a line of code: the part
    /// that scrolls sideways when long lines don't wrap).
    pub outer: Option<&'static str>,
    /// Where the line's inline Markdown starts (after a list marker, a
    /// heading's `#`s, …); `None` on lines without any (code, HTML blocks, a
    /// table's delimiter row).
    pub inline_from: Option<usize>,
    /// The inline HTML elements opened and closed on the line, in the order
    /// they close.
    pub elements: Vec<Element>,
    /// The line breaks (`<br>`): each gets a span of its own, after which
    /// CSS breaks the line.
    pub breaks: Vec<(usize, usize)>,
    /// A table row's column widths, in pixels (`None`: as wide as its
    /// text): each cell's `inner` span is that wide.
    pub widths: Vec<Option<u16>>,
    /// What a tag can't be put inside of without changing it: code spans,
    /// links, URLs, tags, dates, escapes and the character after a
    /// backslash, runs of delimiters (`**`, `` ` ``), character references
    /// and HTML comments.
    pub atoms: Vec<(usize, usize)>,
    /// Dates (`@2026-10-23`): their bytes in the line and the day.
    pub dates: Vec<(usize, usize, notekpr_core::dates::Date)>,
    /// Formulas (`$x$`, `$$x$$`), in order.
    pub maths: Vec<math::Span>,
}

fn set(flags: &mut [Flags], a: usize, b: usize, f: Flags) {
    let n = flags.len();
    for x in &mut flags[a.min(n)..b.min(n).max(a.min(n))] {
        *x |= f;
    }
}

fn free(flags: &[Flags], a: usize, b: usize) -> bool {
    flags[a..b.min(flags.len())]
        .iter()
        .all(|f| f & (PROTECT | MK) == 0)
}

/// A line of code in two parts, its indentation (`ind`) and the rest
/// (`lc`), so that CSS can start wrapped rows under the text rather than
/// under the indentation (where the indentation guides are).
pub fn code_cells(line: &str) -> Vec<(usize, usize, &'static str)> {
    let ind = line.len() - line.trim_start_matches([' ', '\t']).len();
    let mut cells = Vec::with_capacity(2);
    if ind > 0 {
        cells.push((0, ind, "ind"));
    }
    if ind < line.len() {
        cells.push((ind, line.len(), "lc"));
    }
    cells
}

/// Style one line. `resolves(target)` reports whether a wiki link exists.
pub fn style_line(line: &str, block: &Block, resolves: &dyn Fn(&str) -> bool) -> Styled {
    let n = line.len();
    let mut s = Styled {
        flags: vec![0; n],
        ..Default::default()
    };
    match block {
        Block::Code { info, carry, .. } => {
            code::highlight(line, &info.lang, *carry, &mut s.flags);
            s.cells = code_cells(line);
            s.outer = Some("lx");
            return s;
        }
        Block::Fence { info, .. } => {
            // Hidden away from the caret: the header shows the options.
            set(&mut s.flags, 0, n, MK);
            let lang = &info.lang;
            if let Some(i) = line.find(lang.as_str()).filter(|_| !lang.is_empty()) {
                set(&mut s.flags, i, i + lang.len(), LANG);
            }
            return s;
        }
        Block::FrontmatterFence | Block::Frontmatter => return s,
        // Markdown isn't Markdown inside an HTML block.
        Block::Html { kind, .. } => {
            if *kind == html::BlockKind::Comment {
                set(&mut s.flags, 0, n, COMMENT);
            } else {
                html_tags(line, 0, &mut s.flags, &mut vec![]);
                for f in &mut s.flags {
                    *f &= !PROTECT;
                }
            }
            return s;
        }
        Block::Hr => {
            set(&mut s.flags, 0, n, MK);
            return s;
        }
        // A line of display math: its `$$` are syntax, the rest is TeX.
        Block::Math { open, close } => {
            if *open && let Some(at) = line.find("$$") {
                set(&mut s.flags, at, at + 2, MK);
            }
            if *close && let Some(at) = math::closing(line) {
                set(&mut s.flags, at, at + 2, MK);
            }
            return s;
        }
        _ => {}
    }
    let mut start = 0;
    let mut inline_ok = true;
    // Block prefixes.
    match block {
        Block::Heading(_) => {
            let t = line.trim_start_matches(' ');
            let lead = n - t.len();
            let hashes = t.bytes().take_while(|b| *b == b'#').count();
            let mut end = lead + hashes;
            while end < n && line.as_bytes()[end] == b' ' {
                end += 1;
            }
            set(&mut s.flags, 0, end, MK | PROTECT);
            start = end;
        }
        // Quote markers, and on a callout's first line its type: the title
        // is text.
        Block::Quote | Block::Callout(CalloutLine { lazy: false, .. }) => {
            let (_, mut end) = quote_prefix(line);
            if let Block::Callout(c) = block
                && c.title
                && let Some(h) = callout::header(&line[end..])
            {
                end += h.title_at;
            }
            set(&mut s.flags, 0, end, MK | PROTECT);
            start = end;
        }
        Block::List { ordered, task, .. } => {
            if let Some((indent, len, _)) = list_marker(line) {
                let m = indent + len;
                if *ordered {
                    set(&mut s.flags, indent, m, OLNUM | PROTECT);
                } else if task.is_some() {
                    set(&mut s.flags, indent, m, HIDE_ALL | PROTECT);
                } else {
                    set(&mut s.flags, indent, m, BULLET | PROTECT);
                }
                start = m;
                if task.is_some() {
                    let e = (m + 4).min(n);
                    set(&mut s.flags, m, e, TASK | PROTECT);
                    start = e;
                }
            }
        }
        Block::Table { row, align, widths } => {
            s.widths = widths.clone();
            for p in table_pipes(line) {
                s.flags[p] |= MK | PIPE | PROTECT;
            }
            if *row == Row::Delimiter {
                set(&mut s.flags, 0, n, MK | PROTECT);
                inline_ok = false;
            }
            s.cells = table_cells(line)
                .into_iter()
                .enumerate()
                .map(|(k, (a, b))| (a, b, align.get(k).copied().unwrap_or(Align::None).class()))
                .collect();
            s.inner = Some("tc");
        }
        Block::PipeText => {
            for (i, c) in line.char_indices() {
                if c == '|' {
                    s.flags[i] |= PIPE;
                }
            }
        }
        _ => {}
    }
    s.inline_from = inline_ok.then_some(start);
    inline(line, start, &mut s, resolves);
    // A line that is only an embed gets a preview widget.
    let body = line[start..].trim();
    if let Some(t) = body.strip_prefix("![[").and_then(|r| r.strip_suffix("]]")) {
        let t = t.split('|').next().unwrap_or(t);
        s.image = Some(t.to_string());
    } else if body.starts_with("![")
        && body.ends_with(')')
        && let Some(i) = body.find("](")
    {
        let target = &body[i + 2..body.len() - 1];
        if notekpr_core::markdown::is_internal_target(target) {
            s.image = Some(notekpr_core::markdown::percent_decode(target));
        }
    }
    for f in &mut s.flags {
        *f &= !PROTECT;
    }
    s
}

fn inline(line: &str, from: usize, s: &mut Styled, resolves: &dyn Fn(&str) -> bool) {
    let b = line.as_bytes();
    let n = b.len();
    // Escapes.
    let mut i = from;
    while i + 1 < n {
        if b[i] == b'\\' && b[i + 1].is_ascii_punctuation() {
            s.flags[i] |= MK | PROTECT;
            s.flags[i + 1] |= PROTECT;
            s.atoms.push((i, i + 2));
            i += 2;
        } else {
            if b[i] == b'\\' {
                // A tag right after it would be escaped.
                let next = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                s.atoms.push((i, i + 1 + next));
            }
            i += 1;
        }
    }
    // Runs of delimiters (a tag between two would change what they mean)
    // and character references.
    let mut i = from;
    while i < n {
        let run = match b[i] {
            c @ (b'`' | b'*' | b'_' | b'~' | b'=') => {
                b[i..].iter().take_while(|x| **x == c).count()
            }
            b'&' => entity_len(&b[i..]),
            _ => 1,
        };
        if run > 1 {
            s.atoms.push((i, i + run));
        }
        i += run.max(1);
    }
    // Code spans and math, whichever opens first.
    let mut i = from;
    while i < n {
        if b[i] == b'$'
            && s.flags[i] & PROTECT == 0
            && let Some(m) = math::span_at(b, i)
        {
            let d = m.delim();
            set(&mut s.flags, m.open, m.open + d, MK | PROTECT);
            // TeX, not Markdown: its backslashes aren't escapes.
            for f in &mut s.flags[m.content()] {
                *f = (*f & !MK) | MATH | PROTECT;
            }
            set(&mut s.flags, m.close, m.end(), MK | PROTECT);
            s.atoms.push((m.open, m.end()));
            s.maths.push(m);
            i = m.end();
            continue;
        }
        if b[i] == b'`' && s.flags[i] & PROTECT == 0 {
            let run = b[i..].iter().take_while(|c| **c == b'`').count();
            let mut j = i + run;
            let mut close = None;
            while j < n {
                if b[j] == b'`' {
                    let r = b[j..].iter().take_while(|c| **c == b'`').count();
                    if r == run {
                        close = Some(j);
                        break;
                    }
                    j += r;
                } else {
                    j += 1;
                }
            }
            if let Some(c) = close {
                set(&mut s.flags, i, i + run, MK | PROTECT);
                set(&mut s.flags, i + run, c, CODE | PROTECT);
                set(&mut s.flags, c, c + run, MK | PROTECT);
                s.atoms.push((i, c + run));
                i = c + run;
                continue;
            }
            i += run;
            continue;
        }
        i += 1;
    }
    let tags = html_tags(line, from, &mut s.flags, &mut s.atoms);
    html_inline(line, &tags, s);
    // Wiki links and embeds.
    let mut i = from;
    while i + 1 < n {
        if b[i] == b'['
            && b[i + 1] == b'['
            && s.flags[i] & PROTECT == 0
            && let Some(rel) = line[i + 2..].find("]]")
        {
            let inner = &line[i + 2..i + 2 + rel];
            if !inner.is_empty() && !inner.contains('[') {
                let open = if i > from && b[i - 1] == b'!' {
                    i - 1
                } else {
                    i
                };
                let close = i + 2 + rel;
                let (target, alias_at) = match inner.find('|') {
                    Some(p) => (&inner[..p], Some(i + 2 + p)),
                    None => (inner, None),
                };
                let tname = target.split('#').next().unwrap_or(target).trim();
                let ok = tname.is_empty() || resolves(tname);
                set(&mut s.flags, open, i + 2, MK | PROTECT);
                let vis_start = match alias_at {
                    Some(p) => {
                        set(&mut s.flags, i + 2, p + 1, MK | PROTECT);
                        p + 1
                    }
                    None => i + 2,
                };
                set(
                    &mut s.flags,
                    vis_start,
                    close,
                    WIKI | PROTECT | if ok { 0 } else { BROKEN },
                );
                set(&mut s.flags, close, close + 2, MK | PROTECT);
                // A `<br>` in the note's name is part of it, as in the
                // reading view: no break, and shown when the name is.
                let name_end = alias_at.unwrap_or(close);
                for &(a, b) in s
                    .breaks
                    .iter()
                    .filter(|&&(a, _)| a >= i + 2 && a < name_end)
                {
                    let keep = if alias_at.is_some() {
                        !BRK
                    } else {
                        !(BRK | MK)
                    };
                    for f in &mut s.flags[a..b] {
                        *f &= keep;
                    }
                }
                s.breaks.retain(|&(a, _)| a < i + 2 || a >= name_end);
                s.links
                    .push((vis_start, close, Target::Wiki(target.trim().to_string())));
                s.atoms.push((open, close + 2));
                i = close + 2;
                continue;
            }
        }
        i += 1;
    }
    // Markdown links [text](url) and images ![alt](url).
    let mut i = from;
    while i < n {
        if b[i] == b'['
            && s.flags[i] & PROTECT == 0
            && let Some(close_rel) = line[i + 1..].find("](")
        {
            let text_end = i + 1 + close_rel;
            if let Some(paren_rel) = line[text_end + 2..].find(')') {
                let url_end = text_end + 2 + paren_rel;
                if free(&s.flags, i, url_end + 1) {
                    let open = if i > from && b[i - 1] == b'!' {
                        i - 1
                    } else {
                        i
                    };
                    let url = line[text_end + 2..url_end].trim().to_string();
                    set(&mut s.flags, open, i + 1, MK | PROTECT);
                    set(&mut s.flags, i + 1, text_end, LINK);
                    set(&mut s.flags, text_end, url_end + 1, MK | PROTECT);
                    let target = if notekpr_core::markdown::is_internal_target(&url) {
                        Target::Wiki(notekpr_core::markdown::percent_decode(&url))
                    } else {
                        Target::Url(url)
                    };
                    s.links.push((i + 1, text_end, target));
                    s.atoms.push((open, url_end + 1));
                    i = url_end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    // Bare URLs.
    let mut i = from;
    while i < n {
        if (b[i..].starts_with(b"https://") || b[i..].starts_with(b"http://"))
            && s.flags[i] & (PROTECT | MK) == 0
        {
            let end = line[i..]
                .find(|c: char| c.is_whitespace() || c == '<' || c == '>')
                .map(|e| i + e)
                .unwrap_or(n);
            let mut end = end;
            while end > i && matches!(b[end - 1], b'.' | b',' | b')' | b';' | b':' | b'!' | b'?') {
                end -= 1;
            }
            set(&mut s.flags, i, end, URL | PROTECT);
            s.links
                .push((i, end, Target::Url(line[i..end].to_string())));
            s.atoms.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    // Emphasis-like delimiters, longest first.
    for (delim, flag, intraword) in [
        ("**", STRONG, true),
        ("__", STRONG, false),
        ("~~", STRIKE, true),
        ("==", HL, true),
        ("*", EM, true),
        ("_", EM, false),
    ] {
        let d = delim.len();
        let mut i = from;
        while i + d <= n {
            if &b[i..i + d] == delim.as_bytes() && free(&s.flags, i, i + d) {
                let after = line[i + d..].chars().next();
                let before = line[..i].chars().next_back();
                let opens = after.is_some_and(|c| !c.is_whitespace())
                    && (intraword || before.is_none_or(|c| !c.is_alphanumeric()))
                    && !(d == 1 && after == delim.chars().next());
                if opens {
                    let mut j = i + d + 1;
                    let mut found = None;
                    while j + d <= n {
                        if &b[j..j + d] == delim.as_bytes() && free(&s.flags, j, j + d) {
                            let prev = line[..j].chars().next_back();
                            let next = line[j + d..].chars().next();
                            let closes = prev.is_some_and(|c| !c.is_whitespace())
                                && (intraword || next.is_none_or(|c| !c.is_alphanumeric()))
                                && !(d == 1 && next == delim.chars().next());
                            if closes {
                                found = Some(j);
                                break;
                            }
                        }
                        j += 1;
                    }
                    if let Some(j) = found {
                        set(&mut s.flags, i, i + d, MK);
                        set(&mut s.flags, i + d, j, flag);
                        set(&mut s.flags, j, j + d, MK);
                        i = j + d;
                        continue;
                    }
                }
            }
            i += 1;
        }
    }
    // Tags.
    let chars: Vec<(usize, char)> = line.char_indices().filter(|(i, _)| *i >= from).collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        if c != '#' || s.flags[i] & (PROTECT | MK) != 0 {
            continue;
        }
        // As in the reading view, where text after inline HTML starts anew.
        let prev_ok = i == from
            || k == 0
            || chars[k - 1].1.is_whitespace()
            || chars[k - 1].1 == '('
            || s.flags[i - 1] & HTML != 0;
        if !prev_ok {
            continue;
        }
        let len: usize = line[i + 1..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '/'))
            .map(char::len_utf8)
            .sum();
        if len > 0 && !line[i + 1..i + 1 + len].chars().all(|c| c.is_ascii_digit()) {
            set(&mut s.flags, i, i + 1 + len, TAG);
            s.atoms.push((i, i + 1 + len));
        }
    }
    // Dates.
    for (k, &(i, c)) in chars.iter().enumerate() {
        if c != '@' || s.flags[i] & (PROTECT | MK | TAG) != 0 {
            continue;
        }
        let prev = (i > from && k > 0).then(|| chars[k - 1].1);
        if !notekpr_core::dates::starts_date(prev) && !(i > 0 && s.flags[i - 1] & HTML != 0) {
            continue;
        }
        if let Some((len, day)) = notekpr_core::dates::date_after_at(&line[i + 1..])
            && free(&s.flags, i, i + 1 + len)
        {
            set(&mut s.flags, i, i + 1 + len, DATE);
            s.atoms.push((i, i + 1 + len));
            s.dates.push((i, i + 1 + len, day));
        }
    }
}

/// The length of the character reference (`&amp;`, `&#38;`, `&#x26;`) at
/// the start of `s`, or 0.
fn entity_len(s: &[u8]) -> usize {
    let body = |from: usize, ok: fn(&u8) -> bool, max: usize| {
        let len = s[from.min(s.len())..].iter().take_while(|b| ok(b)).count();
        let end = from + len;
        (len > 0 && len <= max && s.get(end) == Some(&b';')).then_some(end + 1)
    };
    let len = match s.get(1) {
        Some(b'#') if matches!(s.get(2), Some(b'x' | b'X')) => body(3, u8::is_ascii_hexdigit, 6),
        Some(b'#') => body(2, u8::is_ascii_digit, 7),
        Some(c) if c.is_ascii_alphabetic() => body(1, u8::is_ascii_alphanumeric, 32),
        _ => None,
    };
    len.unwrap_or(0)
}

/// Mark the raw HTML in `line` from `from` on: tags, and comments (which
/// the reading view hides; added to `comments`). Returns where the tags are.
fn html_tags(
    line: &str,
    from: usize,
    flags: &mut [Flags],
    comments: &mut Vec<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let b = line.as_bytes();
    let mut tags = vec![];
    let mut i = from;
    while i < b.len() {
        if b[i] == b'<'
            && let Some(len) = html::tag_len(&b[i..])
            && free(flags, i, i + len)
        {
            let comment = b[i..].starts_with(b"<!--");
            set(
                flags,
                i,
                i + len,
                if comment { COMMENT } else { HTML } | PROTECT,
            );
            if comment {
                comments.push((i, i + len));
            } else {
                tags.push((i, i + len));
            }
            i += len;
        } else {
            i += 1;
        }
    }
    tags
}

/// How the text inside an inline HTML element looks (`Some(0)`: plain),
/// for the elements whose look the editor shows.
fn html_look(tag: &html::InlineTag) -> Option<Flags> {
    Some(match tag.name.as_str() {
        "b" | "strong" => STRONG,
        "i" | "em" | "cite" | "var" | "dfn" => EM,
        "u" | "ins" => UNDERLINE,
        "s" | "strike" | "del" => STRIKE,
        "mark" => HL,
        "code" | "samp" => CODE,
        "kbd" => KBD,
        "sub" => SUB,
        "sup" => SUP,
        "a" if tag.href.is_some() => LINK,
        "a" | "span" | "font" | "abbr" => 0,
        _ => return None,
    })
}

/// Inline HTML elements opened and closed on the line: their tags are
/// syntax (hidden away from the caret, like Markdown's), and the text
/// between them looks as in the reading view, colors included; a link opens
/// on click. A line break (`<br>`; the reading view drops `</br>`) is
/// syntax too, and breaks the line as in the reading view.
fn html_inline(line: &str, tags: &[(usize, usize)], s: &mut Styled) {
    let mut open: Vec<(usize, usize, html::InlineTag)> = vec![];
    for &(a, b) in tags {
        let Some(tag) = html::inline_tag(&line[a..b]) else {
            continue;
        };
        if tag.name == "br" && !tag.closing {
            set(&mut s.flags, a, b, MK | BRK);
            s.breaks.push((a, b));
            continue;
        }
        if html_look(&tag).is_none() {
            continue;
        }
        if !tag.closing {
            open.push((a, b, tag));
            continue;
        }
        let Some(k) = open.iter().rposition(|(_, _, o)| o.name == tag.name) else {
            continue;
        };
        let (oa, ob, o) = open.remove(k);
        set(&mut s.flags, oa, ob, MK);
        set(&mut s.flags, a, b, MK);
        let mut look = html_look(&o).unwrap_or(0);
        if o.colors.background.is_some() {
            // A highlight in a color of its own.
            look &= !HL;
        }
        set(&mut s.flags, ob, a, look);
        set_colors(&mut s.flags[ob..a], o.colors);
        s.elements.push(Element {
            open: (oa, ob),
            close: (a, b),
            colors: o.colors,
        });
        if let Some(href) = o.href {
            let target = if notekpr_core::markdown::is_internal_target(&href) {
                Target::Wiki(notekpr_core::markdown::percent_decode(&href))
            } else {
                Target::Url(href)
            };
            s.links.push((ob, a, target));
        }
    }
}

/// Escape text for insertion as HTML. A carriage return is written as a
/// reference: a browser reads a raw one as a line feed.
pub fn escape(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
}

/// Render a styled line to inner HTML. The text content of the result equals `line`.
pub fn line_html(line: &str, st: &Styled) -> String {
    line_html_inner(line, st, None)
}

/// [`line_html`] with widgets (`data-w`, not text): each date followed by
/// its label, `label(day)`, and each formula by its rendering.
pub fn line_html_with(
    line: &str,
    st: &Styled,
    label: &dyn Fn(notekpr_core::dates::Date) -> String,
) -> String {
    line_html_inner(line, st, Some(label))
}

fn line_html_inner(
    line: &str,
    st: &Styled,
    label: Option<&dyn Fn(notekpr_core::dates::Date) -> String>,
) -> String {
    if line.is_empty() {
        return "<br>".to_string();
    }
    let mut out = String::with_capacity(line.len() * 2);
    if let Some(class) = st.outer {
        out.push_str("<span class=\"");
        out.push_str(class);
        out.push_str("\">");
    }
    let link_at = |i: usize| st.links.iter().position(|(a, b, _)| i >= *a && i < *b);
    let cell_at = |i: usize| st.cells.iter().position(|c| c.0 == i);
    let close_cell = if st.inner.is_some() {
        "</span></span>"
    } else {
        "</span>"
    };
    let mut i = 0;
    while i < line.len() {
        // Table cells wrap the runs inside them.
        if let Some(k) = cell_at(i) {
            if i > 0 {
                out.push_str(close_cell);
            }
            out.push_str("<span class=\"");
            out.push_str(st.cells[k].2);
            out.push_str("\">");
            if let Some(inner) = st.inner {
                out.push_str("<span class=\"");
                out.push_str(inner);
                out.push('"');
                if let Some(Some(w)) = st.widths.get(k) {
                    out.push_str(" style=\"width:");
                    out.push_str(&w.to_string());
                    out.push_str("px\"");
                }
                out.push('>');
            }
        }
        let f = st.flags[i];
        let l = link_at(i);
        let mut j = i + line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        while j < line.len()
            && st.flags[j] == f
            && link_at(j) == l
            && cell_at(j).is_none()
            && !st.maths.iter().any(|m| m.end() == j)
            && !st.breaks.iter().any(|b| b.0 == j)
        {
            j += line[j..].chars().next().map(char::len_utf8).unwrap_or(1);
        }
        let text = &line[i..j];
        if f == 0 && l.is_none() {
            escape(text, &mut out);
        } else {
            out.push_str("<span class=\"");
            out.push_str(&classes(f));
            out.push('"');
            if let Some(k) = l {
                out.push_str(" data-link=\"");
                out.push_str(&k.to_string());
                out.push('"');
            }
            out.push('>');
            escape(text, &mut out);
            out.push_str("</span>");
        }
        if let Some(label) = label
            && let Some((_, _, day)) = st.dates.iter().find(|d| d.1 == j)
        {
            out.push_str("<span class=\"w dw\" contenteditable=\"false\" data-w=\"1\" title=\"");
            out.push_str(&day.to_string());
            out.push_str("\">");
            escape(&label(*day), &mut out);
            out.push_str("</span>");
        }
        if label.is_some()
            && let Some(m) = st.maths.iter().find(|m| m.end() == j)
        {
            out.push_str(if m.display {
                "<span class=\"w mw md\" contenteditable=\"false\" data-w=\"1\">"
            } else {
                "<span class=\"w mw\" contenteditable=\"false\" data-w=\"1\">"
            });
            math::html(&line[m.content()], m.display, &mut out);
            out.push_str("</span>");
        }
        i = j;
    }
    if !st.cells.is_empty() {
        out.push_str(close_cell);
    }
    if st.outer.is_some() {
        out.push_str("</span>");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_html() {
        let st = |line: &str| style_line(line, &Block::Paragraph, &|_| true);
        // Tags that open and close on the line are syntax; the text between
        // them takes the look, Markdown in it still counts.
        let line = "a <kbd>K</kbd> <i>**b**</i> c";
        let s = st(line);
        let at = |t: &str| line.find(t).unwrap();
        assert_eq!(s.flags[at("<kbd>")], MK | HTML);
        assert_eq!(s.flags[at("K<")], KBD);
        assert_eq!(s.flags[at("</kbd>")], MK | HTML);
        assert_eq!(s.flags[at("b*")], EM | STRONG);
        assert_eq!(classes(s.flags[at("<i>")]), "mk ht");
        // Unpaired, or not one whose look the editor shows: plain tags.
        let s = st("<b>x <script>y</script>");
        assert_eq!(s.flags[0], HTML);
        assert_eq!(s.flags[3], 0);
        assert_eq!(s.flags[5], HTML);
        // Nested and misnested.
        let line = "<b><u>x</u></b> <sub>1<sup>2</sub>3</sup>";
        let s = st(line);
        let at = |t: &str| line.find(t).unwrap();
        assert_eq!(s.flags[at("x")], STRONG | UNDERLINE);
        assert_eq!(s.flags[at("1")], SUB);
        assert_eq!(s.flags[at("2")], SUB | SUP);
        assert_eq!(s.flags[at("3")], SUP);
        // Links open like Markdown's.
        let line = "<a href=\"Some%20note\">x</a> <a href='https://e.org'>y</a> <a>z</a>";
        let s = st(line);
        let at = |t: &str| line.find(t).unwrap();
        assert_eq!(s.flags[at("x")], LINK);
        assert_eq!(s.flags[at("z")], 0);
        assert_eq!(s.flags[at("<a>")], MK | HTML);
        let targets: Vec<_> = s.links.iter().map(|l| l.2.clone()).collect();
        assert_eq!(
            targets,
            [
                Target::Wiki("Some note".into()),
                Target::Url("https://e.org".into())
            ]
        );
    }

    #[test]
    fn line_breaks() {
        let st = |line: &str, block: &Block| style_line(line, block, &|_| true);
        // `<br>`, however written, is syntax that breaks the line; each one
        // is a span of its own, so two in a row break twice.
        let line = "a<br>b<BR/><br />c</br>d <b>e<br>f</b>";
        let s = st(line, &Block::Paragraph);
        let at = |t: &str| line.find(t).unwrap();
        assert_eq!(s.flags[at("<br>")], MK | HTML | BRK);
        assert_eq!(classes(s.flags[at("<BR/>")]), "mk ht brk");
        assert_eq!(s.flags[at("b<")], 0);
        assert_eq!(s.flags[at("e<")], STRONG);
        assert_eq!(
            s.flags[line.rfind("<br>").unwrap()],
            MK | HTML | BRK | STRONG
        );
        // `</br>` isn't one: the reading view drops it.
        assert_eq!(s.flags[at("</br>")], HTML);
        assert_eq!(s.breaks.len(), 4);
        let html = line_html(line, &s);
        assert_eq!(
            html.matches("<span class=\"mk ht brk\">").count(),
            3,
            "{html}"
        );
        assert!(html.contains(
            "<span class=\"mk ht brk\">&lt;BR/&gt;</span><span class=\"mk ht brk\">&lt;br /&gt;</span>"
        ));
        // Not in code, nor escaped.
        let line = "`a<br>b` \\<br>";
        let s = st(line, &Block::Paragraph);
        assert!(s.flags.iter().all(|f| f & BRK == 0) && s.breaks.is_empty());
        // Nor in a note's name, which shows it as text, as the reading view
        // does; in a link's own label it breaks.
        let line = "[[A<br>B]] [[Known<br>x|y<br>z]]";
        let s = st(line, &Block::Paragraph);
        let at = |t: &str| line.find(t).unwrap();
        assert_eq!(s.flags[at("<br>B")] & (MK | BRK | WIKI), WIKI);
        assert_eq!(s.flags[at("<br>x")] & (MK | BRK), MK);
        assert_eq!(s.flags[at("<br>z")] & (MK | BRK), MK | BRK);
        assert_eq!(s.breaks, [(at("<br>z"), at("<br>z") + 4)]);
        // In a table's cell, as in the reading view.
        let line = "| foo<br>bar | x |";
        let block = Block::Table {
            row: Row::Body,
            align: vec![Align::None, Align::None],
            widths: vec![],
        };
        let s = st(line, &block);
        assert_eq!(s.flags[line.find("<br>").unwrap()], MK | HTML | BRK);
        assert!(
            line_html(line, &s).starts_with(
                "<span class=\"td\"><span class=\"tc\"><span class=\"mk tp\">|</span> foo<span class=\"mk ht brk\">&lt;br&gt;</span>bar "
            )
        );
    }

    #[test]
    fn inline_colors() {
        let st = |line: &str| style_line(line, &Block::Paragraph, &|_| true);
        let line = "<span style=\"color: #e44045\">R <font color=blue>B</font></span> \
                    <mark style=\"background: gold\">Y</mark> <mark>H</mark> \
                    <span class=\"fg-green bg-pink\">G</span>";
        let s = st(line);
        let at = |t: &str| s.flags[line.find(t).unwrap()];
        // The innermost element's color wins; tags are syntax.
        assert_eq!(classes(at("R ")), "fg-red");
        assert_eq!(classes(at("B<")), "fg-blue");
        assert_eq!(classes(at("<font")), "mk ht fg-red");
        // A hashtag right after a tag is one, as in the reading view.
        let h = st("<b>#tag</b> x#no");
        assert_eq!(h.flags[3], TAG | STRONG);
        assert_eq!(h.flags[13], 0);
        assert_eq!(classes(at("Y<")), "bg-yellow");
        assert_eq!(classes(at("H<")), "hl");
        assert_eq!(
            colors(at("G<")),
            Colors {
                text: Some(Color::Green),
                background: Some(Color::Pink),
            }
        );
        // Elements, in the order they close.
        let tags: Vec<_> = s
            .elements
            .iter()
            .map(|e| {
                (
                    &line[e.open.0..e.open.1],
                    &line[e.close.0..e.close.1],
                    e.colors.text,
                )
            })
            .collect();
        assert_eq!(tags[0], ("<font color=blue>", "</font>", Some(Color::Blue)));
        assert_eq!(tags[1].2, Some(Color::Red));
        assert_eq!(tags.len(), 5);
    }

    #[test]
    fn list_items_nest_by_indentation() {
        let depths = |text: &str| -> Vec<Option<u8>> {
            let lines: Vec<&str> = text.split('\n').collect();
            classify(&lines)
                .into_iter()
                .map(|b| match b {
                    Block::List { depth, .. } => Some(depth),
                    _ => None,
                })
                .collect()
        };
        // Two spaces (the editor's Tab), four, tabs: one level each.
        assert_eq!(
            depths("- a\n  - b\n    - c\n      - d\n- e"),
            [Some(0), Some(1), Some(2), Some(3), Some(0)]
        );
        assert_eq!(
            depths("- a\n    - b\n        - c\n    - d"),
            [Some(0), Some(1), Some(2), Some(1)]
        );
        assert_eq!(
            depths("- a\n\t- b\n\t\t- c\n\t- d"),
            [Some(0), Some(1), Some(2), Some(1)]
        );
        // Under a numbered item, text after a blank line, back out by one.
        assert_eq!(
            depths("1. a\n   - b\n\n   - c\n     - d\n   - e\n2. f"),
            [Some(0), Some(1), None, Some(1), Some(2), Some(1), Some(0)]
        );
        // A line of text ends the list: what follows starts again.
        assert_eq!(
            depths("- a\n  - b\n\ntext\n  - c"),
            [Some(0), Some(1), None, None, Some(0)]
        );
        // The line's class: •, ◦, then ▪ further in; tasks and numbers keep
        // theirs.
        let lines = ["- a", "  - b", "    - c", "      - d", "  - [ ] e"];
        let classes: Vec<_> = classify(&lines).iter().map(|b| b.class()).collect();
        assert_eq!(
            classes,
            ["ln li", "ln li lv1", "ln li lv2", "ln li lv2", "ln li task"]
        );
        assert_eq!(columns("\t \t"), 8);
        assert_eq!(columns("  \t"), 4);
    }

    #[test]
    fn where_tags_can_go() {
        let task = Block::List {
            ordered: false,
            task: Some(false),
            depth: 0,
        };
        let atoms = |s: Styled| {
            let mut a = s.atoms;
            a.sort();
            a
        };
        let s = style_line("- [ ] a `<b>x</b>` [[n]] **b**", &task, &|_| true);
        assert_eq!(s.inline_from, Some(6));
        // Tags in a code span are text.
        assert!(s.elements.is_empty());
        assert_eq!(atoms(s), vec![(8, 18), (19, 24), (25, 27), (28, 30)]);
        let s = style_line(
            "x <!-- c --> \\* https://a.b #t",
            &Block::Paragraph,
            &|_| true,
        );
        assert_eq!(atoms(s), vec![(2, 12), (13, 15), (16, 27), (28, 30)]);
        let s = style_line("``a \\é &amp; &#x26; &x; ~~~", &Block::Paragraph, &|_| {
            true
        });
        assert_eq!(
            atoms(s),
            vec![(0, 2), (4, 7), (8, 13), (14, 20), (21, 24), (25, 28)]
        );
        let blocks = classify(&["| a |", "| --- |", "```", "x"]);
        assert_eq!(
            style_line("| a |", &blocks[0], &|_| true).inline_from,
            Some(0)
        );
        assert_eq!(
            style_line("| --- |", &blocks[1], &|_| true).inline_from,
            None
        );
        assert_eq!(style_line("x", &blocks[3], &|_| true).inline_from, None);
    }

    #[test]
    fn html_blocks() {
        use html::BlockKind as K;
        let h = |kind, last| Block::Html { kind, last };
        // A block-level tag runs to the blank line; Markdown inside it isn't.
        let k = classify(&[
            "<div>",
            "**x**",
            "",
            "<details>",
            "<summary>S</summary>",
            "",
            "text",
            "</details>",
        ]);
        assert_eq!(
            k[..3],
            [h(K::Block, false), h(K::Block, true), Block::Blank]
        );
        assert_eq!(
            k[3..6],
            [h(K::Block, false), h(K::Block, true), Block::Blank]
        );
        assert_eq!(k[6..], [Block::Paragraph, h(K::Block, true)]);
        // A comment runs to its end, blank lines and all.
        let k = classify(&["<!-- a", "", "b -->", "c"]);
        assert_eq!(
            k,
            [
                h(K::Comment, false),
                h(K::Comment, false),
                h(K::Comment, true),
                Block::Paragraph
            ]
        );
        // A lone tag starts a block, except right after a paragraph's line.
        let k = classify(&["<img src=\"a.png\">", "", "text", "<span>", "- item", "<b>"]);
        assert_eq!(k[0], h(K::Tag, true));
        assert_eq!(k[3], Block::Paragraph);
        assert_eq!(k[5], Block::Lazy { quote: false });
        assert_eq!(classify(&["- item", "<div>"])[1], h(K::Block, true));
        // Markdown inside an HTML block isn't styled.
        let s = style_line("<b>**x**</b>", &h(K::Block, true), &|_| true);
        assert!(s.flags[3..8].iter().all(|f| *f == 0));
        assert!(s.flags.iter().all(|f| f & PROTECT == 0));
    }

    #[test]
    fn display_math_blocks() {
        let m = |open, close| Block::Math { open, close };
        let k = classify(&["$$", "x^2", "$$", "after", "", "$$ a", "b $$", "$$y$$"]);
        assert_eq!(
            k,
            [
                m(true, false),
                m(false, false),
                m(false, true),
                Block::Paragraph,
                Block::Blank,
                m(true, false),
                m(false, true),
                Block::Paragraph,
            ]
        );
        // One that never closes ends where its paragraph does: at a blank
        // line, or a line starting a block.
        let k = classify(&["$$", "x", "", "# h"]);
        assert_eq!(
            k,
            [
                m(true, false),
                m(false, false),
                Block::Blank,
                Block::Heading(1)
            ]
        );
        let k = classify(&["$$", "+ 1", "$$"]);
        assert_eq!(k[0], m(true, false));
        assert!(matches!(k[1], Block::List { .. }), "{:?}", k[1]);
        assert_eq!(k[2], m(true, false));
        // In a list item, and the list goes on after it.
        let k = classify(&["- a", "  $$", "  x", "  $$", "  - b"]);
        assert_eq!(k[1..4], [m(true, false), m(false, false), m(false, true)]);
        assert!(matches!(k[4], Block::List { depth: 1, .. }), "{:?}", k[4]);
        // In code it's code.
        let k = classify(&["```", "$$", "```"]);
        assert!(matches!(k[1], Block::Code { .. }));
        // Its `$$` are syntax; TeX isn't Markdown.
        let s = style_line("x **y** $$", &m(false, true), &|_| true);
        assert_eq!(s.flags[8], MK);
        assert!(s.flags[..8].iter().all(|f| *f == 0));
    }

    #[test]
    fn inline_math() {
        let line = r"a $\frac{1}{2}$ b `$c$` $5 and $$d$$";
        let s = flags_of(line);
        let at = |t: &str| line.find(t).unwrap();
        assert_eq!(s.flags[at("$\\frac")], MK);
        assert_eq!(s.flags[at("\\frac")], MATH);
        assert_eq!(s.flags[at("c$")], CODE);
        assert_eq!(s.flags[at("5")], 0);
        assert_eq!(s.flags[at("d$")], MATH);
        let spans: Vec<_> = s
            .maths
            .iter()
            .map(|m| (&line[m.content()], m.display))
            .collect();
        assert_eq!(spans, [(r"\frac{1}{2}", false), ("d", true)]);
        assert!(s.atoms.contains(&(at("$\\frac"), at(" b"))));
        // Each formula is followed by its rendering (a widget, not text).
        let html = line_html_with("$x$$y$", &flags_of("$x$$y$"), &|d| d.to_string());
        assert_eq!(html.matches("<span class=\"w mw\"").count(), 2, "{html}");
        assert!(html.contains("<math>"), "{html}");
        // Without widgets: only the text.
        assert!(!line_html("$x$", &flags_of("$x$")).contains("<math"));
    }

    #[test]
    fn toggles_the_task_box_after_the_marker() {
        let cases = [
            ("- [x] buy [ ] boxes", Some("- [ ] buy [ ] boxes")),
            ("- [ ] buy [x] boxes", Some("- [x] buy [x] boxes")),
            ("1. [X] done", Some("1. [ ] done")),
            ("  * [ ] nested", Some("  * [x] nested")),
            ("> - [ ] quoted", Some("> - [x] quoted")),
            ("> > 2) [x] deep", Some("> > 2) [ ] deep")),
            ("- [ ] 日本 [x]", Some("- [x] 日本 [x]")),
            ("- [ ]", Some("- [x]")),
            ("text with [ ] box", None),
            ("- not a [ ] task", None),
            ("-[ ] no space", None),
            ("", None),
            (">", None),
        ];
        for (line, want) in cases {
            assert_eq!(toggle_task(line).as_deref(), want, "{line:?}");
        }
    }

    fn flags_of(line: &str) -> Styled {
        let b = classify(&[line]);
        style_line(line, &b[0], &|t| t == "Exists")
    }

    #[test]
    fn lazy_continuation_lines() {
        let lazy = Block::Lazy { quote: false };
        let k = classify(&[
            "- [ ] Sow",
            "| Bed | Plant |",
            "| --- | --- |",
            "more",
            "",
            "| a | b |",
            "| - | - |",
        ]);
        assert_eq!(
            &k[1..4],
            &[lazy.clone(), lazy.clone(), lazy.clone()],
            "a table under an item is part of it"
        );
        assert_eq!(k[4], Block::Blank);
        assert!(
            matches!(k[5], Block::Table { .. }),
            "after a blank line, a table"
        );
        let k = classify(&["> said", "text", "", "text"]);
        assert_eq!(k[1], Block::Lazy { quote: true });
        assert_eq!(k[3], Block::Paragraph);
        // Blocks that end a paragraph end the continuation.
        let k = classify(&["- a", "# H", "- b", "> q", "```", "x", "```", "- c", "---"]);
        assert_eq!(k[1], Block::Heading(1));
        assert!(matches!(k[2], Block::List { .. }));
        assert_eq!(k[3], Block::Quote);
        assert!(matches!(k[4], Block::Fence { .. }));
        assert_eq!(k[8], Block::Hr);
        // An empty item or quote has nothing to continue.
        assert_eq!(classify(&["- ", "text"])[1], Block::Paragraph);
        assert_eq!(classify(&["> ", "text"])[1], Block::Paragraph);
    }

    #[test]
    fn callouts() {
        let line = |kind, outer, title, lazy, last| {
            Block::Callout(CalloutLine {
                kind,
                outer,
                title,
                lazy,
                last,
            })
        };
        let k = classify(&[
            "> [!WARNING]- Mind **the** gap",
            "> text",
            "lazy text",
            ">",
            "> more",
            "",
            "> [!x]",
        ]);
        assert_eq!(k[0], line(Kind::Warning, None, true, false, false));
        assert_eq!(k[1], line(Kind::Warning, None, false, false, false));
        assert_eq!(k[2], line(Kind::Warning, None, false, true, false));
        assert_eq!(k[3], line(Kind::Warning, None, false, false, false));
        assert_eq!(k[4], line(Kind::Warning, None, false, false, true));
        assert_eq!(k[5], Block::Blank);
        assert_eq!(k[6], line(Kind::Note, None, true, false, true));
        // Only the first line of a quote can name a type.
        let k = classify(&["> said", "> [!note]", ">", "> [!note]", "text"]);
        assert!(k.iter().all(|b| !matches!(b, Block::Callout(_))), "{k:?}");
        assert_eq!(k[4], Block::Lazy { quote: true });
        // Nested: in a callout, and after it the outer one again.
        let k = classify(&[
            "> [!note]",
            "> > [!tip] In",
            "> > x",
            ">",
            "> back",
            "after",
        ]);
        assert_eq!(k[0], line(Kind::Note, None, true, false, false));
        assert_eq!(k[1], line(Kind::Tip, Some(Kind::Note), true, false, false));
        assert_eq!(k[2], line(Kind::Tip, Some(Kind::Note), false, false, true));
        assert_eq!(k[3], line(Kind::Note, None, false, false, false));
        assert_eq!(k[4], line(Kind::Note, None, false, false, false));
        assert_eq!(k[5], line(Kind::Note, None, false, true, true));
        // Fewer markers continue a deeper callout's text lazily.
        let k = classify(&["> > [!tip]", "> lazy", "> >", "> plain"]);
        assert_eq!(k[1], line(Kind::Tip, None, false, false, false));
        assert_eq!(k[2], line(Kind::Tip, None, false, false, true));
        assert_eq!(k[3], Block::Quote);
        // Markers after indentation count (an empty quote has no text to
        // continue).
        assert_eq!(
            classify(&["\u{a0}>", "a"]),
            [Block::Quote, Block::Paragraph]
        );
        // A plain quote nested in a callout is part of it.
        let k = classify(&["> [!info]", "> > quoted"]);
        assert_eq!(k[1], line(Kind::Info, None, false, false, true));
        // Classes, and the first line's type is syntax: the title is text.
        assert_eq!(
            classify(&["> [!tip]", "> > [!bug]"])[1].class(),
            "ln quote callout callout-bug cot cob nest in-tip"
        );
        let t = "> [!WARNING]- Mind **the** gap";
        let s = style_line(t, &classify(&[t])[0], &|_| true);
        assert_eq!(s.inline_from, Some(t.find("Mind").unwrap()));
        assert!(
            s.flags[..t.find("Mind").unwrap()]
                .iter()
                .all(|f| f & MK != 0)
        );
        assert_eq!(s.flags[t.find("Mind").unwrap()], 0);
        assert_eq!(s.flags[t.find("the").unwrap()], STRONG);
        let t = "> [!tip]";
        assert!(
            style_line(t, &classify(&[t])[0], &|_| true)
                .flags
                .iter()
                .all(|f| f & MK != 0)
        );
    }

    #[test]
    fn blocks() {
        let lines = [
            "# T",
            "",
            "- a",
            "- [x] done",
            "1. one",
            "```rust",
            "let x = 1;",
            "```",
            "> q",
            "---",
            "| a | b |",
        ];
        let k = classify(&lines);
        assert_eq!(k[0], Block::Heading(1));
        assert_eq!(k[1], Block::Blank);
        assert_eq!(
            k[2],
            Block::List {
                ordered: false,
                task: None,
                depth: 0
            }
        );
        assert_eq!(
            k[3],
            Block::List {
                ordered: false,
                task: Some(true),
                depth: 0
            }
        );
        assert_eq!(
            k[4],
            Block::List {
                ordered: true,
                task: None,
                depth: 0
            }
        );
        assert!(matches!(k[5], Block::Fence { .. }));
        assert!(matches!(k[6], Block::Code { .. }));
        assert!(matches!(k[7], Block::Fence { .. }));
        assert_eq!(k[8], Block::Quote);
        assert_eq!(k[9], Block::Hr);
        assert_eq!(k[10], Block::PipeText);
    }

    #[test]
    fn tables() {
        let lines = [
            "| Name | Qty | Note |",
            "| :--- | --: | :-: |",
            "| a | 1 | x \\| y |",
            "| b | 2",
            "",
            "| not | a table |",
            "| x |",
        ];
        let k = classify(&lines);
        let align = vec![Align::Left, Align::Right, Align::Center];
        assert_eq!(
            k[0],
            Block::Table {
                row: Row::Header,
                align: align.clone(),
                widths: vec![],
            }
        );
        assert_eq!(
            k[1],
            Block::Table {
                row: Row::Delimiter,
                align: align.clone(),
                widths: vec![],
            }
        );
        assert_eq!(
            k[2],
            Block::Table {
                row: Row::Body,
                align: align.clone(),
                widths: vec![],
            }
        );
        assert_eq!(
            k[3],
            Block::Table {
                row: Row::Body,
                align,
                widths: vec![],
            }
        );
        assert_eq!(k[4], Block::Blank);
        assert_eq!(
            (k[5].clone(), k[6].clone()),
            (Block::PipeText, Block::PipeText)
        );
        assert_eq!(table_cell_texts(lines[2]), vec!["a", "1", "x \\| y"]);
        assert_eq!(table_cell_texts(lines[3]), vec!["b", "2"]);
        assert_eq!(table_cells("| a | b |"), vec![(0, 4), (4, 9)]);
        // Rendering keeps the source text and wraps each cell.
        let s = style_line(lines[0], &k[0], &|_| false);
        let html = line_html(lines[0], &s);
        assert_eq!(html.matches("<span class=\"td").count(), 3);
        assert!(html.contains("<span class=\"td ar\">") && html.contains("<span class=\"td ac\">"));
        // Each cell's text is in a `tc` span of its own (CSS sizes it).
        assert_eq!(html.matches("<span class=\"tc\">").count(), 3);
        assert!(html.starts_with("<span class=\"td\"><span class=\"tc\">"));
        assert!(html.ends_with("</span></span>"));
        let text: String = {
            let mut t = String::new();
            let mut in_tag = false;
            for c in html.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    c if !in_tag => t.push(c),
                    _ => {}
                }
            }
            t
        };
        assert_eq!(text, lines[0]);
        // A header with a different number of cells than the delimiter row is not a table.
        assert_eq!(classify(&["| a | b |", "| --- |"])[0], Block::PipeText);
    }

    #[test]
    fn column_widths_are_read_strictly() {
        let w = |l: &str| column_widths(l);
        assert_eq!(
            w("<!-- widths: 120 auto 300 -->"),
            Some(vec![Some(120), None, Some(300)])
        );
        assert_eq!(w("<!--widths:120-->"), Some(vec![Some(120)]));
        assert_eq!(
            w("<!--  widths:  80\tauto  --> \r"),
            Some(vec![Some(80), None])
        );
        // Clamped: nothing disappears, nothing takes the page.
        assert_eq!(
            w("<!-- widths: 0 1 9999 -->"),
            Some(vec![Some(MIN_COLUMN), Some(MIN_COLUMN), Some(MAX_COLUMN)])
        );
        // Anything but numbers and `auto` and it's no widths line: nothing
        // of it could reach a page's styles.
        for bad in [
            "<!-- widths: 120px -->",
            "<!-- widths: 10em auto -->",
            "<!-- widths: 120; background: url(https://e.org/x) -->",
            "<!-- widths: 120 \"> -->",
            "<!-- widths: -5 -->",
            "<!-- widths: 1.5 -->",
            "<!-- widths: 12345 -->",
            "<!-- widths: AUTO -->",
            "<!-- widths: -->",
            "<!-- widths: 120 -- 80 -->",
            "<!-- Widths: 120 -->",
            "<!-- width: 120 -->",
            "<!-- widths: 120 --> and more",
            " <!-- widths: 120 -->",
            "<!-- widths: 120",
            "widths: 120",
        ] {
            assert_eq!(w(bad), None, "{bad}");
        }
        let many = format!("<!-- widths:{} -->", " 50".repeat(MAX_COLUMNS));
        assert_eq!(w(&many).map(|v| v.len()), Some(MAX_COLUMNS));
        let more = format!("<!-- widths:{} -->", " 50".repeat(MAX_COLUMNS + 1));
        assert_eq!(w(&more), None);
        // Written back the way it's read.
        assert_eq!(
            widths_line(&[Some(120), None]).as_deref(),
            Some("<!-- widths: 120 auto -->")
        );
        assert_eq!(widths_line(&[None, None]), None);
    }

    #[test]
    fn tables_take_the_widths_line_above_them() {
        let k = classify(&[
            "<!-- widths: 120 auto -->",
            "| a | b |",
            "| --- | --- |",
            "| c | d |",
            "",
            "| e |",
            "| --- |",
        ]);
        assert!(matches!(
            &k[0],
            Block::Html {
                kind: html::BlockKind::Comment,
                last: true
            }
        ));
        for b in &k[1..4] {
            let Block::Table { widths, .. } = b else {
                panic!("{b:?}")
            };
            assert_eq!(widths, &[Some(120), None]);
        }
        // Not another table's, not across a blank line, nor indented.
        assert!(matches!(&k[5], Block::Table { widths, .. } if widths.is_empty()));
        for lines in [
            ["<!-- widths: 120 -->", "", "| a |", "| --- |"],
            ["  <!-- widths: 120 -->", "| a |", "| --- |", ""],
            ["<!-- widths: 120 -->", "text", "| a |", "| --- |"],
        ] {
            let k = classify(&lines);
            assert!(
                k.iter()
                    .all(|b| !matches!(b, Block::Table { widths, .. } if !widths.is_empty())),
                "{lines:?}"
            );
        }
        // Each cell's text gets its column's width.
        let s = style_line("| c | d |", &k[3], &|_| true);
        let html = line_html("| c | d |", &s);
        assert!(
            html.starts_with("<span class=\"td\"><span class=\"tc\" style=\"width:120px\">"),
            "{html}"
        );
        assert_eq!(html.matches("style=").count(), 1, "{html}");
    }

    #[test]
    fn setting_a_columns_width_writes_the_widths_line() {
        let edit = |text: &str, row: usize, column: usize, width: Option<u16>| {
            let c = Doc::classify(text);
            column_width_edit(c.doc(text), row, column, width).map(|(a, b, s)| {
                let mut t = text.to_string();
                t.replace_range(a..b, &s);
                t
            })
        };
        let t = "Intro\n| a | b |\n| --- | --- |\n| c | d |\n";
        // From any row of it; a new line above its header.
        let t1 = edit(t, 3, 1, Some(200)).unwrap();
        assert_eq!(
            t1,
            "Intro\n<!-- widths: auto 200 -->\n| a | b |\n| --- | --- |\n| c | d |\n"
        );
        // Changed in place, clamped.
        let t2 = edit(&t1, 2, 0, Some(5)).unwrap();
        assert_eq!(
            t2,
            format!(
                "Intro\n<!-- widths: {MIN_COLUMN} 200 -->\n| a | b |\n| --- | --- |\n| c | d |\n"
            )
        );
        // Back to fitting their text: the line goes when no column has a width.
        let t3 = edit(&t2, 4, 0, None).unwrap();
        assert_eq!(t3, t1);
        assert_eq!(edit(&t3, 4, 1, None).unwrap(), t);
        // Nothing to change; not a table; no such column.
        assert_eq!(edit(&t1, 3, 1, Some(200)), None);
        assert_eq!(edit(t, 3, 0, None), None);
        assert_eq!(edit(t, 0, 0, Some(100)), None);
        assert_eq!(edit(t, 3, 2, Some(100)), None);
        // Under the end of a longer comment, which only looks like a
        // widths line: a widths line of its own.
        let t4 = "<!-- note\n<!-- widths: 80 -->\n| a |\n| --- |";
        assert_eq!(
            edit(t4, 2, 0, Some(90)).unwrap(),
            "<!-- note\n<!-- widths: 80 -->\n<!-- widths: 90 -->\n| a |\n| --- |"
        );
        // A table at the very top.
        assert_eq!(
            edit("| a |\n| --- |", 0, 0, Some(90)).unwrap(),
            "<!-- widths: 90 -->\n| a |\n| --- |"
        );
    }

    #[test]
    fn tables_without_outer_pipes() {
        let lines = [
            "Name | Qty",
            "--- | --:",
            "a | 1",
            "b | 2",
            "",
            "after | text",
        ];
        let k = classify(&lines);
        let align = vec![Align::None, Align::Right];
        assert_eq!(
            k[0],
            Block::Table {
                row: Row::Header,
                align: align.clone(),
                widths: vec![],
            }
        );
        assert_eq!(
            k[3],
            Block::Table {
                row: Row::Body,
                align,
                widths: vec![],
            }
        );
        assert_eq!(k[4], Block::Blank);
        assert_eq!(k[5], Block::Paragraph, "a line with a pipe is just text");
        assert_eq!(table_cell_texts("a | 1"), vec!["a", "1"]);
        assert_eq!(table_cells("a | 1"), vec![(0, 2), (2, 5)]);
        // Text over a `---` line stays a setext heading, and a list ends a table.
        assert_ne!(classify(&["Title", "---"])[0], classify(&lines)[0]);
        let k = classify(&["a | b", "- | -", "- item | x"]);
        assert!(matches!(k[1], Block::Table { .. }));
        assert!(matches!(k[2], Block::List { .. }));
    }

    #[test]
    fn table_keys() {
        let t = "intro\n| A | B |\n| --- | --- |\n| a1 | b1 |\nafter";
        let at = |s: &str| t.find(s).unwrap();
        // Tab: next cell, then the first cell of the next row (skipping the delimiter row).
        assert_eq!(
            table_tab(t, at("A |"), false),
            Some(TableKey::Move(at("B |")))
        );
        assert_eq!(
            table_tab(t, at("B |"), false),
            Some(TableKey::Move(at("a1")))
        );
        assert_eq!(
            table_tab(t, at("a1"), false),
            Some(TableKey::Move(at("b1")))
        );
        // Tab in the last cell adds a row.
        let end = at("b1 |") + 4;
        assert_eq!(
            table_tab(t, at("b1"), false),
            Some(TableKey::Edit {
                from: end,
                to: end,
                insert: "\n|  |  |".into(),
                caret: end + 3
            })
        );
        // Shift+Tab goes back, across rows.
        assert_eq!(
            table_tab(t, at("a1"), true),
            Some(TableKey::Move(at("B |")))
        );
        assert_eq!(
            table_tab(t, at("B |"), true),
            Some(TableKey::Move(at("A |")))
        );
        // Enter on the header adds a row below the delimiter row; on a body row, below it.
        let delim_end = at("| --- | --- |") + "| --- | --- |".len();
        assert!(
            matches!(table_enter(t, at("A")), Some(TableKey::Edit { from, .. }) if from == delim_end)
        );
        assert!(
            matches!(table_enter(t, at("a1")), Some(TableKey::Edit { from, .. }) if from == end)
        );
        // Enter on an empty row ends the table.
        let t2 = "| A |\n| - |\n|  |";
        assert_eq!(
            table_enter(t2, t2.len() - 1),
            Some(TableKey::Edit {
                from: 12,
                to: 16,
                insert: "\n".into(),
                caret: 13
            })
        );
        // Outside tables nothing happens.
        assert_eq!(table_tab(t, 1, false), None);
        assert_eq!(table_enter(t, t.len()), None);
    }

    #[test]
    fn dates_show_as_widgets_after_their_source() {
        let line = "Due @2026-10-23, (@2026-10-24) `@2026-10-25` me@2026-10-26 @2026-02-30 **@2026-10-27**";
        let s = flags_of(line);
        let at = |sub: &str| line.find(sub).unwrap();
        let days: Vec<String> = s.dates.iter().map(|(_, _, d)| d.to_string()).collect();
        assert_eq!(
            days,
            ["2026-10-23", "2026-10-24", "2026-10-27"],
            "not in code, a word or an invalid day"
        );
        assert_eq!((s.dates[0].0, s.dates[0].1), (at("@2026-10-23"), at(", (")));
        assert!(
            s.flags[at("@2026-10-23")] & DATE != 0 && s.flags[at("@2026-10-25") + 1] & DATE == 0
        );
        assert!(s.flags[at("@2026-10-27")] & (DATE | STRONG) == DATE | STRONG);
        assert!(s.atoms.contains(&(at("@2026-10-23"), at(", ("))));
        let html = line_html_with("On @2026-10-23.", &flags_of("On @2026-10-23."), &|d| {
            format!("<{d}>")
        });
        assert_eq!(
            html,
            "On <span class=\"dt\">@2026-10-23</span><span class=\"w dw\" contenteditable=\"false\" \
             data-w=\"1\" title=\"2026-10-23\">&lt;2026-10-23&gt;</span>."
        );
    }

    #[test]
    fn inline_styles() {
        let s = flags_of("a **b** *c* `d` [[Exists]] [[Nope|alias]] #tag [x](https://e.x)");
        let line = "a **b** *c* `d` [[Exists]] [[Nope|alias]] #tag [x](https://e.x)";
        let at = |sub: &str| line.find(sub).unwrap();
        assert!(s.flags[at("**")] & MK != 0);
        assert!(s.flags[at("b**")] & STRONG != 0);
        assert!(s.flags[at("c*")] & EM != 0);
        assert!(s.flags[at("d`")] & CODE != 0);
        assert!(s.flags[at("Exists")] & WIKI != 0 && s.flags[at("Exists")] & BROKEN == 0);
        assert!(s.flags[at("alias")] & BROKEN != 0);
        assert!(s.flags[at("Nope")] & MK != 0);
        assert!(s.flags[at("#tag")] & TAG != 0);
        assert!(s.flags[at("x]")] & LINK != 0);
        assert_eq!(s.links.len(), 3);
        // HTML text content equals the source.
        let html = line_html(line, &s);
        let stripped: String = {
            let mut out = String::new();
            let mut in_tag = false;
            for c in html.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    c if !in_tag => out.push(c),
                    _ => {}
                }
            }
            out.replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
        };
        assert_eq!(stripped, line);
    }

    #[test]
    fn multibyte_text_never_panics() {
        for line in [
            "# Welcome 👋 **bold** ✓",
            "é*à*ü https://x.y/ü 🎉",
            "- [ ] tâche *ital* `cödé` [[Ñote]]",
            "👋👋 ==hl== ~~s~~ _u_",
        ] {
            let s = flags_of(line);
            assert_eq!(s.flags.len(), line.len());
            let _ = line_html(line, &s);
        }
    }

    #[test]
    fn snake_case_is_not_emphasis() {
        let s = flags_of("my_var_name and snake_case_word");
        assert!(s.flags.iter().all(|f| f & EM == 0));
    }
}
