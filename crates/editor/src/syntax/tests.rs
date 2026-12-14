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
        format!("Intro\n<!-- widths: {MIN_COLUMN} 200 -->\n| a | b |\n| --- | --- |\n| c | d |\n")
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
    assert!(matches!(table_enter(t, at("a1")), Some(TableKey::Edit { from, .. }) if from == end));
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
    let line =
        "Due @2026-10-23, (@2026-10-24) `@2026-10-25` me@2026-10-26 @2026-02-30 **@2026-10-27**";
    let s = flags_of(line);
    let at = |sub: &str| line.find(sub).unwrap();
    let days: Vec<String> = s.dates.iter().map(|(_, _, d)| d.to_string()).collect();
    assert_eq!(
        days,
        ["2026-10-23", "2026-10-24", "2026-10-27"],
        "not in code, a word or an invalid day"
    );
    assert_eq!((s.dates[0].0, s.dates[0].1), (at("@2026-10-23"), at(", (")));
    assert!(s.flags[at("@2026-10-23")] & DATE != 0 && s.flags[at("@2026-10-25") + 1] & DATE == 0);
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
fn tags_are_what_the_index_finds() {
    // After a comma too; a `/` at the end isn't part of the tag.
    let line = "a,#tag #work/ x#no (#p) #12 #a/b/.";
    let s = flags_of(line);
    let mut tags = vec![];
    let mut i = 0;
    while i < line.len() {
        if s.flags[i] & TAG == 0 {
            i += 1;
            continue;
        }
        let end = (i..line.len())
            .find(|&j| s.flags[j] & TAG == 0)
            .unwrap_or(line.len());
        tags.push(&line[i..end]);
        i = end;
    }
    assert_eq!(tags, vec!["#tag", "#work", "#p", "#a/b"]);
    let at = |sub: &str| line.find(sub).unwrap();
    assert!(s.atoms.contains(&(at("#tag"), at("#tag") + 4)));
    assert!(s.atoms.contains(&(at("#work"), at("#work") + 5)));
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
