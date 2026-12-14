use super::*;

fn run(
    text: &str,
    sel: (usize, usize),
    f: impl Fn(&EditorState) -> Option<Transaction>,
) -> (String, (usize, usize)) {
    let mut st = EditorState::new(text.to_string());
    st.set_selection(Selection::new(sel.0, sel.1));
    if let Some(t) = f(&st) {
        st.apply(t);
    }
    (st.text().to_string(), st.selection().pair())
}

#[test]
fn typed_day_words_become_dates() {
    let today = notekpr_core::dates::Date::parse("2026-10-23").unwrap();
    let typing = |text: &str, data: &'static str| {
        let at = text.len();
        let mut st = EditorState::new(text.to_string());
        st.today = Some(today);
        st.set_selection(Selection::cursor(at));
        if let Some(t) = type_text(&st, at, at, data) {
            st.apply(t);
        }
        st.text().to_string()
    };
    assert_eq!(typing("Call @today", " "), "Call @2026-10-23 ");
    assert_eq!(typing("(@Tomorrow", ")"), "(@2026-10-24)");
    assert_eq!(
        typing("- [ ] since @yesterday", "."),
        "- [ ] since @2026-10-22."
    );
    // Still a word, inside a word, in code, a URL or a heading's syntax.
    for (text, data) in [
        ("@today", "s"),
        ("me@today", " "),
        ("`@today", " "),
        ("```\n@today", " "),
        ("https://x.org/@today", " "),
        ("@todays", " "),
    ] {
        assert_eq!(typing(text, data), format!("{text}{data}"), "{text}");
    }
    // Without a day (no view yet): text.
    let mut st = EditorState::new("@today".into());
    st.set_selection(Selection::cursor(6));
    let t = type_text(&st, 6, 6, " ").unwrap();
    st.apply(t);
    assert_eq!(st.text(), "@today ");
}

#[test]
fn the_days_an_at_may_become() {
    let query = |text: &str| {
        let mut st = EditorState::new(text.to_string());
        st.set_selection(Selection::cursor(text.len()));
        date_query(&st).map(|q| (q.at, q.days.iter().map(|(w, _)| *w).collect::<Vec<_>>()))
    };
    assert_eq!(
        query("Due @"),
        Some((4, vec!["today", "tomorrow", "yesterday"]))
    );
    assert_eq!(query("Due @To"), Some((4, vec!["today", "tomorrow"])));
    assert_eq!(query("@y"), Some((0, vec!["yesterday"])));
    for none in ["Due @x", "a@to", "`@to", "@to day", "@2026-10-23 "] {
        assert_eq!(query(none), None, "{none}");
    }
    // Picked: the date, a space after it unless one follows.
    let day = notekpr_core::dates::Date::parse("2026-10-24").unwrap();
    assert_eq!(
        run("Due @tom", (8, 8), |st| insert_date(st, 4, day)),
        ("Due @2026-10-24 ".into(), (16, 16))
    );
    assert_eq!(
        run("Due @tom then", (8, 8), |st| insert_date(st, 4, day)),
        ("Due @2026-10-24 then".into(), (15, 15))
    );
}

#[test]
fn enter_closes_a_code_block_nothing_closes() {
    // A new block: closed, the caret inside.
    assert_eq!(
        run("```py", (5, 5), newline),
        ("```py\n\n```".into(), (6, 6))
    );
    // Text below it was never meant to be code.
    assert_eq!(
        run("```py\nhello", (5, 5), newline),
        ("```py\n\n```\nhello".into(), (6, 6))
    );
    // The same fence (and indentation) closes it.
    assert_eq!(run("  ~~~~", (6, 6), newline).0, "  ~~~~\n\n  ~~~~");
    // Typed above another block, a fence pairs with that block's: closed.
    assert_eq!(
        run("```\n```\nx\n```", (3, 3), newline).0,
        "```\n\n```\n```\nx\n```"
    );
    // A closed block: Enter is Enter.
    assert_eq!(run("```py\nx\n```", (5, 5), newline).0, "```py\n\nx\n```");
    // Not at the end of the fence: Enter is Enter.
    assert_eq!(run("```py", (3, 3), newline).0, "```\npy");
}

#[test]
fn pasting_after_an_open_fence_closes_the_block() {
    let paste_at = |text: &str, at: usize, t: &'static str| {
        run(text, (at, at), move |st| paste(st, at, at, t))
    };
    assert_eq!(
        paste_at("```sh", 5, "ls -la\r\npwd\n"),
        ("```sh\nls -la\npwd\n```".into(), (16, 16))
    );
    // A closed block, or elsewhere: pasted as it is.
    assert_eq!(paste_at("```sh\n```", 5, "ls").0, "```shls\n```");
    assert_eq!(paste_at("text", 4, "\nls").0, "text\nls");
}

#[test]
fn enter_continues_and_ends_lists() {
    assert_eq!(
        run("- milk", (6, 6), newline),
        ("- milk\n- ".into(), (9, 9))
    );
    // Ending the list leaves a blank line: text right under an item
    // would continue it.
    assert_eq!(
        run("- milk\n- ", (9, 9), newline),
        ("- milk\n\n".into(), (8, 8))
    );
    assert_eq!(run("- ", (2, 2), newline), ("".into(), (0, 0)));
    assert_eq!(
        run("> said\n> ", (9, 9), newline),
        ("> said\n\n".into(), (8, 8))
    );
    assert_eq!(
        run("1. one", (6, 6), newline),
        ("1. one\n2. ".into(), (10, 10))
    );
    assert_eq!(
        run("- [x] done", (10, 10), newline),
        ("- [x] done\n- [ ] ".into(), (17, 17))
    );
    assert_eq!(
        run("  - sub\n  - ", (12, 12), newline),
        ("  - sub\n- ".into(), (10, 10))
    );
    assert_eq!(
        run("> quote", (7, 7), newline),
        ("> quote\n> ".into(), (10, 10))
    );
    assert_eq!(
        run("```\n  code\n```", (10, 10), newline),
        ("```\n  code\n  \n```".into(), (13, 13))
    );
    assert_eq!(run("plain", (2, 2), newline), ("pl\nain".into(), (3, 3)));
    // A callout continues from its first line and ends like a quote.
    assert_eq!(
        run("> [!tip] Title", (14, 14), newline),
        ("> [!tip] Title\n> ".into(), (17, 17))
    );
    assert_eq!(
        run("> [!tip]\n> a\n> ", (15, 15), newline),
        ("> [!tip]\n> a\n\n".into(), (14, 14))
    );
}

#[test]
fn callouts_from_the_toolbar() {
    use callout::Kind;
    let make = |kind| move |st: &EditorState| command(st, Command::Callout(kind));
    // On an empty line: the callout, the caret on its next line.
    assert_eq!(
        run("a\n\nb", (2, 2), make(Kind::Tip)),
        ("a\n> [!tip]\n> \nb".into(), (13, 13))
    );
    // Selected lines become its text, still selected; blank lines stay in it.
    assert_eq!(
        run("x\none\n\ntwo\ny", (3, 9), make(Kind::Warning)),
        ("x\n> [!warning]\n> one\n>\n> two\ny".into(), (18, 27))
    );
    // A caret in a line: that line.
    assert_eq!(
        run("text", (2, 2), make(Kind::Note)),
        ("> [!note]\n> text".into(), (14, 14))
    );
    // A quote's first line gets the type, the quote isn't nested.
    assert_eq!(
        run("> said\n> more", (3, 3), make(Kind::Quote)).0,
        "> [!quote]\n> said\n> more"
    );
    // In a callout: another type, the title, folding and case kept.
    assert_eq!(
        run("> [!NOTE]- Title\n> text", (20, 20), make(Kind::Caution)),
        ("> [!CAUTION]- Title\n> text".into(), (23, 23))
    );
    assert_eq!(
        run("> [!faq]\n> why", (12, 12), make(Kind::Bug)).0,
        "> [!bug]\n> why"
    );
    // The same type: nothing to do.
    assert_eq!(
        run("> [!info]\n> x", (11, 11), make(Kind::Info)).0,
        "> [!info]\n> x"
    );
    // In a nested one: that one.
    assert_eq!(
        run(
            "> [!note]\n> > [!tip]\n> > x\n> y",
            (23, 23),
            make(Kind::Danger)
        )
        .0,
        "> [!note]\n> > [!danger]\n> > x\n> y"
    );
}

#[test]
fn backspace_after_a_marker_removes_it() {
    assert_eq!(
        run("- ", (2, 2), |s| delete_backward(s, None)),
        ("".into(), (0, 0))
    );
    assert_eq!(
        run("- [ ] ", (6, 6), |s| delete_backward(s, None)),
        ("".into(), (0, 0))
    );
    assert_eq!(
        run("ab日", (5, 5), |s| delete_backward(s, None)),
        ("ab".into(), (2, 2))
    );
    assert_eq!(
        run("ab日", (0, 0), |s| delete_forward(s, None)),
        ("b日".into(), (0, 0))
    );
}

#[test]
fn tables_by_keys() {
    let t = "| A | B |\n| --- | --- |\n| a1 | b1 |";
    let (out, sel) = run(t, (2, 2), |s| tab(s, false));
    assert_eq!((out.as_str(), sel), (t, (6, 6)));
    let (out, _) = run(t, (t.len() - 2, t.len() - 2), |s| tab(s, false));
    assert_eq!(out, format!("{t}\n|  |  |"));
    let (out, _) = run(t, (2, 2), newline);
    assert_eq!(out, "| A | B |\n| --- | --- |\n|  |  |\n| a1 | b1 |");
    // A column's width goes in a line above the table; the caret stays
    // on its text.
    let at = t.find("b1").unwrap();
    let (out, sel) = run(t, (at, at), |s| set_column_width(s, 2, 1, Some(150)));
    let line = "<!-- widths: auto 150 -->\n";
    assert_eq!(
        (out.as_str(), sel),
        (&*format!("{line}{t}"), (at + line.len(), at + line.len()))
    );
    let (out, _) = run(&out, (0, 0), |s| set_column_width(s, 1, 1, None));
    assert_eq!(out, t);
}

#[test]
fn line_commands() {
    let (out, _) = run("a\nb", (0, 3), |s| command(s, Command::Bullet));
    assert_eq!(out, "- a\n- b");
    let (out, _) = run("- a\n- b", (0, 7), |s| command(s, Command::Numbered));
    assert_eq!(out, "1. a\n2. b");
    let (out, _) = run("title", (2, 2), |s| command(s, Command::Heading(2)));
    assert_eq!(out, "## title");
    let (out, _) = run("## title", (4, 4), |s| command(s, Command::Heading(2)));
    assert_eq!(out, "title");
    let (out, sel) = run("x 日本 y", (2, 8), |s| command(s, Command::Bold));
    assert_eq!((out.as_str(), sel), ("x **日本** y", (4, 10)));
    let (out, _) = run("- [ ] a\n- [x] b", (0, 0), |s| toggle_task(s, 1));
    assert_eq!(out, "- [ ] a\n- [ ] b");
    let (out, _) = run("- [ ] a", (0, 0), |s| toggle_task(s, 0));
    assert_eq!(out, "- [x] a");
}

#[test]
fn floor_char_stays_on_boundaries() {
    let s = "a日b";
    assert_eq!(floor_char(s, 0), 0);
    assert_eq!(floor_char(s, 2), 1);
    assert_eq!(floor_char(s, 3), 1);
    assert_eq!(floor_char(s, 4), 4);
    assert_eq!(floor_char(s, 99), s.len());
    assert_eq!(prev_char(s, 3), 0);
    assert_eq!(next_char(s, 2), 4);
}

#[test]
fn formatting_next_to_multibyte_text_never_panics() {
    let samples = [
        "日本語",
        "**日**",
        "a日*",
        "日~~x~~本",
        "é`ü`ö",
        "👍==👍==",
        "",
    ];
    let pairs = [
        ("**", "**"),
        ("*", "*"),
        ("~~", "~~"),
        ("==", "=="),
        ("`", "`"),
    ];
    for t in samples {
        for a in 0..=t.len() + 2 {
            for b in 0..=t.len() + 2 {
                for (open, close) in pairs {
                    let (c, (x, y)) = wrap_toggle(t, a, b, open, close);
                    let out = c.apply(t).unwrap();
                    assert!(out.is_char_boundary(x.min(out.len())), "{t:?} {a} {b}");
                    assert!(out.is_char_boundary(y.min(out.len())), "{t:?} {a} {b}");
                }
            }
        }
    }
}

const R: &str = "<span style=\"color: #e44045\">";
const B: &str = "<span style=\"color: #3a7bdf\">";
const Y: &str = "<span style=\"background-color: #ffd0004d\">";

fn text_color(c: Option<Color>) -> impl Fn(&EditorState) -> Option<Transaction> {
    move |st| command(st, Command::TextColor(c))
}

fn background(c: Option<Color>) -> impl Fn(&EditorState) -> Option<Transaction> {
    move |st| command(st, Command::Background(c))
}

#[test]
fn colors_the_selection_and_changes_or_removes_it() {
    let (red, blue, plain) = (
        text_color(Some(Color::Red)),
        text_color(Some(Color::Blue)),
        text_color(None),
    );
    let t = "a big word";
    let (out, sel) = run(t, (2, 5), &red);
    assert_eq!(out, format!("a {R}big</span> word"));
    assert_eq!(&out[sel.0..sel.1], "big");
    // The same color again changes nothing; another one changes the tag.
    assert_eq!(run(&out, sel, &red).0, out);
    let (blued, sel) = run(&out, sel, &blue);
    assert_eq!(blued, format!("a {B}big</span> word"));
    assert_eq!(run(&blued, sel, &plain).0, t);
    // With its tags selected too; white space at the ends stays out.
    assert_eq!(run(&out, (0, out.len()), &plain).0, t);
    assert_eq!(run(t, (1, 6), &red).0, format!("a {R}big</span> word"));
    // Text and background colors are separate.
    let (both, _) = run(&out, sel, background(Some(Color::Yellow)));
    assert_eq!(both, format!("a {R}{Y}big</span></span> word"));
    assert_eq!(
        run(&both, (0, both.len()), &plain).0,
        format!("a {Y}big</span> word")
    );
}

#[test]
fn colors_part_of_colored_text() {
    let (blue, plain) = (text_color(Some(Color::Blue)), text_color(None));
    let t = format!("{R}abcde</span>");
    let o = R.len();
    assert_eq!(
        run(&t, (o + 2, o + 3), &blue).0,
        format!("{R}ab</span>{B}c</span>{R}de</span>")
    );
    assert_eq!(
        run(&t, (o + 2, o + 3), &plain).0,
        format!("{R}ab</span>c{R}de</span>")
    );
    assert_eq!(run(&t, (o, o + 2), &plain).0, format!("ab{R}cde</span>"));
    assert_eq!(
        run(&t, (o + 3, o + 5), &plain).0,
        format!("{R}abc</span>de")
    );
    // Over the end of it.
    let t = format!("{R}abc</span>def");
    let d = t.find('d').unwrap();
    assert_eq!(
        run(&t, (o + 2, d + 1), &blue).0,
        format!("{R}ab</span>{B}cd</span>ef")
    );
    // Over several: one element.
    let t = format!("{R}a</span> b {B}c</span>");
    assert_eq!(run(&t, (0, t.len()), &blue).0, format!("{B}a b c</span>"));
    // An element that sets both colors keeps the other one.
    let both = "<span style=\"color: red; background: yellow\">";
    let t = format!("{both}abc</span>");
    let o = both.len();
    assert_eq!(
        run(&t, (o + 1, o + 2), &plain).0,
        format!("{both}a</span>{Y}b</span>{both}c</span>")
    );
    assert_eq!(run(&t, (o, o + 3), &plain).0, format!("{Y}abc</span>"));
}

#[test]
fn other_elements_stay_nested() {
    let red = text_color(Some(Color::Red));
    assert_eq!(
        run("<b>abc</b>def", (5, 11), &red).0,
        format!("<b>ab</b>{R}<b>c</b>d</span>ef")
    );
    assert_eq!(
        run("<b>abc</b>", (4, 5), &red).0,
        format!("<b>a{R}b</span>c</b>")
    );
    assert_eq!(
        run(
            &format!("{R}<b>abc</b></span>"),
            (R.len() + 4, R.len() + 5),
            text_color(None)
        )
        .0,
        format!("{R}<b>a</b></span><b>b</b>{R}<b>c</b></span>")
    );
}

#[test]
fn the_caret_colors_its_colored_text_or_word() {
    let (red, blue) = (text_color(Some(Color::Red)), text_color(Some(Color::Blue)));
    // Other editors' tags count.
    let t = "<font color=\"red\">xy</font> z";
    let (out, sel) = run(t, (19, 19), &blue);
    assert_eq!(out, format!("{B}xy</span> z"));
    assert_eq!(sel, (B.len() + 1, B.len() + 1));
    let t = "<mark style=\"background: #FFB86CA6;\">x</mark>";
    assert_eq!(
        run(t, (37, 37), background(Some(Color::Green))).0,
        "<span style=\"background-color: #30a46c4d\">x</span>"
    );
    let (out, sel) = run("one two", (5, 5), &red);
    assert_eq!(out, format!("one {R}two</span>"));
    assert_eq!(sel, (5 + R.len(), 5 + R.len()));
    // No word: a pair to type into, which takes another color or goes.
    let (out, sel) = run("a  b", (2, 2), &red);
    assert_eq!(out, format!("a {R}</span> b"));
    assert_eq!(sel, (2 + R.len(), 2 + R.len()));
    let (out, sel) = run(&out, sel, &blue);
    assert_eq!(out, format!("a {B}</span> b"));
    assert_eq!(run(&out, sel, text_color(None)).0, "a  b");
    assert_eq!(run("a  b", (2, 2), text_color(None)).0, "a  b");
}

#[test]
fn colors_keep_markdown_working() {
    let red = text_color(Some(Color::Red));
    let t = "# Title\n- item\n\n| a | b |\n| --- | --- |\n| c | d |\n```\ncode\n```";
    assert_eq!(
        run(t, (0, t.len()), &red).0,
        format!(
            "# {R}Title</span>\n- {R}item</span>\n\n| {R}a</span> | {R}b</span> |\n\
             | --- | --- |\n| {R}c</span> | {R}d</span> |\n```\ncode\n```"
        )
    );
    // Code spans, links and the like are colored whole.
    assert_eq!(
        run("a `code` [[Note]] b", (4, 12), &red).0,
        format!("a {R}`code` [[Note]]</span> b")
    );
    assert_eq!(
        run("**bold**", (3, 5), &red).0,
        format!("**b{R}ol</span>d**")
    );
    // Whole lines of everyday Markdown take the color.
    for (line, want) in [
        (
            "Visit https://example.org today",
            format!("{R}Visit https://example.org today</span>"),
        ),
        (
            "See [[Note]], `code` and #tag",
            format!("{R}See [[Note]], `code` and #tag</span>"),
        ),
        (
            "**bold** and *it* \\*",
            format!("{R}**bold** and *it* \\*</span>"),
        ),
        ("- [ ] #tag first", format!("- [ ] {R}#tag first</span>")),
        ("> [a](b) &amp; c", format!("> {R}[a](b) &amp; c</span>")),
    ] {
        assert_eq!(run(line, (0, line.len()), &red).0, want, "{line}");
    }
}

/// Lines the property tests once found to break this: colors change
/// only tags, never what a line shows or how lines are read.
#[test]
fn colors_leave_odd_lines_alone() {
    let shown = |st: &EditorState| -> Vec<String> {
        (0..st.doc().line_count())
            .map(|i| {
                let line = st.doc().line(i);
                let s = syntax::style_line(line, st.block(i), &|_| true);
                let mut tag = vec![false; line.len()];
                for e in &s.elements {
                    tag[e.open.0..e.open.1].fill(true);
                    tag[e.close.0..e.close.1].fill(true);
                }
                line.char_indices()
                    .filter(|(i, _)| !tag[*i])
                    .map(|(_, c)| c)
                    .collect()
            })
            .collect()
    };
    for t in [
        // An unpaired tag is text to the editor.
        "# <span style=\"color: #e44045\">",
        // An empty element holds a line's start.
        "<span style=\"color: #e44045\"></span><!-- c -->",
        // Misnested.
        "<mark style=\"background: gold\">**<b></mark></b>",
        // Two backticks would become a code span around a tag.
        "\tx\n**\n    ``<mark style=\"background: gold\"></span>word||",
        // A tag after a backslash would be escaped.
        "</span>**</span>\\*",
        "# \\***word</span></span>word",
        "a\\",
        // Not before a table's first pipe.
        "| ",
        // Taking tags away would make two backticks one run.
        "<span style=\"color: #e44045\">`<span style=\"color: #e44045\">\
         <span style=\"color: #e44045\">`<span style=\"color: #e44045\">`</span>",
    ] {
        let before = EditorState::new(t.to_string());
        let bounds: Vec<usize> = t.char_indices().map(|(i, _)| i).chain([t.len()]).collect();
        // Every selection of short lines; of long ones, those at an end.
        let some = |x: usize, y: usize| t.len() < 60 || x == 0 || y == t.len() || x == y;
        for (k, &x) in bounds.iter().enumerate() {
            for &y in bounds[k..].iter().filter(|&&y| some(x, y)) {
                for cmd in [
                    Command::TextColor(Some(Color::Gray)),
                    Command::TextColor(None),
                    Command::Background(Some(Color::Red)),
                ] {
                    let mut st = EditorState::new(t.to_string());
                    st.set_selection(Selection::new(x, y));
                    if let Some(tr) = command(&st, cmd) {
                        st.apply(tr);
                    }
                    let what = format!("{t:?} {x}..{y} {cmd:?} → {:?}", st.text());
                    assert_eq!(st.blocks(), before.blocks(), "{what}");
                    assert_eq!(shown(&st), shown(&before), "{what}");
                }
            }
        }
    }
}

#[test]
fn wrap_toggle_wraps_and_unwraps() {
    let apply = |t: &str, c: &ChangeSet| c.apply(t).unwrap();
    let (c, sel) = wrap_toggle("x 日本 y", 2, 8, "**", "**");
    assert_eq!(apply("x 日本 y", &c), "x **日本** y");
    assert_eq!(sel, (4, 10));
    let (c, sel) = wrap_toggle("x **日本** y", 4, 10, "**", "**");
    assert_eq!(apply("x **日本** y", &c), "x 日本 y");
    assert_eq!(sel, (2, 8));
    // Caret inside a word wraps the word.
    let (c, _) = wrap_toggle("über", 2, 2, "*", "*");
    assert_eq!(apply("über", &c), "*über*");
    // Caret between spaces inserts an empty pair.
    let (c, sel) = wrap_toggle("日  本", 4, 4, "`", "`");
    assert_eq!(apply("日  本", &c), "日 `` 本");
    assert_eq!(sel, (5, 5));
}
