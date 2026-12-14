use super::*;

fn render(s: &str) -> String {
    let note = |t: &str| (t == "Known").then(|| "id1".to_string());
    let att = |t: &str| (t == "pic.png").then(|| "a1".to_string());
    to_html(s, &Ctx::new(&note, &att))
}

#[test]
fn neutralises_html_and_bad_links() {
    let h = render(
        "<script>alert(1)</script>\n\n[x](javascript:alert(1)) <img src=x onerror=alert(1)>\n\n<iframe src=\"https://example.org\"></iframe>",
    );
    assert!(!h.contains("<script") && !h.contains("alert"), "{h}");
    assert!(!h.contains("onerror") && !h.contains("<img src"), "{h}");
    assert!(!h.contains("javascript:"), "{h}");
    assert!(!h.contains("iframe"), "{h}");
    let h = render("<div style=\"position:fixed\" class=\"wl\" data-note=\"id1\" id=x>a</div>");
    assert!(h.contains("<div>a</div>"), "{h}");
}

#[test]
fn math_and_chemistry() {
    let h = render("Euler: $e^{i\\pi} + 1 = 0$, costs $5 and $10.");
    assert_eq!(h.matches("<math").count(), 1, "{h}");
    assert!(h.contains("costs $5 and $10."), "{h}");
    let h = render("$$\n\\frac{a}{b}\n$$\n\n\\$x$ is a dollar");
    assert!(
        h.contains("<span class=\"mathblock\"><math display=\"block\">"),
        "{h}"
    );
    assert!(
        h.contains("<mfrac>") && h.contains("$x$ is a dollar"),
        "{h}"
    );
    let h = render("Water: $\\ce{H2O}$");
    assert!(h.contains("<math") && !h.contains("\\ce"), "{h}");
    // Text in a formula is text; one that can't be shown says why.
    let h = render("$\\text{<img src=x onerror=alert(1)>}$ $\\frac{1}$");
    assert!(!h.contains("<img"), "{h}");
    assert!(h.contains("<span class=\"merr\" title=\""), "{h}");
    // Not in code.
    let h = render("`$x$`\n\n```\n$y$\n```");
    assert!(!h.contains("<math"), "{h}");
}

#[test]
fn diagrams_are_what_the_context_draws() {
    let note = |_: &str| None;
    let src = "```mermaid\nflowchart LR\n  A --> B\n```";
    let drawn = |what: Option<Drawing>| {
        let draw = move |code: &str| {
            assert_eq!(code, "flowchart LR\n  A --> B");
            what.clone()
        };
        to_html(
            src,
            &Ctx {
                diagram: &draw,
                ..Ctx::new(&note, &note)
            },
        )
    };
    let h = drawn(Some(Drawing::Svg("<svg id=\"d\"></svg>".into())));
    assert!(
        h.contains("<div class=\"diagram\"><svg id=\"d\"></svg></div>"),
        "{h}"
    );
    assert!(!h.contains("<pre"), "{h}");
    // One that can't be drawn: its code, and why.
    let h = drawn(Some(Drawing::Failed("a <reason>".into())));
    assert!(h.contains("<pre") && h.contains("A --&gt; B"), "{h}");
    assert!(
        h.contains("class=\"dgerr\"") && h.contains("a &lt;reason&gt;"),
        "{h}"
    );
    assert!(drawn(Some(Drawing::Loading)).contains("class=\"dgload\""));
    // Where nothing draws diagrams, the code; other code isn't drawn.
    assert!(drawn(None).contains("<pre"));
    let h = to_html("```rust\nfn x() {}\n```", &Ctx::new(&note, &note));
    assert!(!h.contains("diagram"), "{h}");
}

#[test]
fn renders_allowed_html() {
    let h = render("Press <kbd>Ctrl</kbd>+<kbd>K</kbd>, H<sub>2</sub>O <!-- secret -->");
    assert!(
        h.contains("Press <kbd>Ctrl</kbd>+<kbd>K</kbd>, H<sub>2</sub>O"),
        "{h}"
    );
    assert!(!h.contains("secret"), "{h}");
    // HTML around Markdown, the way GitHub reads it.
    let h = render("<details>\n<summary>More</summary>\n\nSome **bold** text\n\n</details>");
    assert!(h.contains("<details>\n<summary>More</summary>"), "{h}");
    assert!(h.contains("<p>Some <strong>bold</strong> text</p>"), "{h}");
    assert!(h.contains("</details>"), "{h}");
    let h = render("<table>\n<tr><td colspan=\"2\" align=\"right\">a &amp; b</td></tr>\n</table>");
    assert!(
        h.contains("<td colspan=\"2\" align=\"right\">a &amp; b</td>"),
        "{h}"
    );
    // Code is code.
    assert!(render("`<b>x</b>`").contains("<code>&lt;b&gt;x&lt;/b&gt;</code>"));
}

#[test]
fn html_links_and_images_follow_the_markdown_rules() {
    let h = render(
        "<a href=\"Known\">k</a> <a href=\"https://e.org\" title=\"t\">e</a> <a href=\"&#106;avascript:x\">j</a>",
    );
    assert!(
        h.contains("<a class=\"wl\" href=\"#\" data-note=\"id1\">k</a>"),
        "{h}"
    );
    assert!(
        h.contains("<a href=\"https://e.org\" target=\"_blank\" rel=\"noopener noreferrer nofollow\" title=\"t\">e</a>"),
        "{h}"
    );
    assert!(h.contains("<a>j</a>"), "{h}");
    let h =
        render("<img src=\"pic.png\" width=\"200\" alt=\"p\"> <img src=\"https://e.org/x.png\">");
    assert!(
        h.contains("<img class=\"att\" data-att=\"a1\" alt=\"p\" width=\"200\">"),
        "{h}"
    );
    assert!(
        h.contains("class=\"extimg\" href=\"https://e.org/x.png\""),
        "{h}"
    );
    assert!(!h.contains("<img src"), "{h}");
}

#[test]
fn highlights_like_the_editor() {
    let html = render;
    assert!(html("a ==b c== d").contains("a <mark>b c</mark> d"));
    assert!(html("==**bold**==").contains("<mark><strong>bold</strong></mark>"));
    // Unpaired, or with spaces on the wrong side: as typed.
    assert!(html("a == b").contains("a == b"));
    assert!(html("x == y ==z").contains("x == y ==z"));
    // Not across paragraphs, not in code, not in link targets.
    let two = html("==one\n\ntwo==");
    assert!(!two.contains("<mark>"), "{two}");
    assert!(html("`==x==`").contains("<code>==x==</code>"));
    let link = html("[t](https://example.org/?a==b) ==hi==");
    assert!(
        link.contains("href=\"https://example.org/?a==b\""),
        "{link}"
    );
    assert!(link.contains("<mark>hi</mark>"), "{link}");
}

#[test]
fn links_to_a_heading_keep_it() {
    let note = |s: &str| (s == "Plan").then(|| "n1".to_string());
    let attachment = |_: &str| None;
    let h = to_html("see [[Plan#Next steps]]", &Ctx::new(&note, &attachment));
    assert!(
        h.contains("data-note=\"n1\" data-heading=\"Next steps\""),
        "{h}"
    );
}

#[test]
fn a_tables_widths_line_sizes_its_columns() {
    let h = render(
        "Intro\n\n<!-- widths: 120 auto 9999 -->\n| a | b | c |\n| --- | --- | --- |\n| x | y | z |\n",
    );
    assert!(
        h.contains("<th><div class=\"tc\" style=\"width:120px\" data-table=\"3\">a</div></th>"),
        "{h}"
    );
    assert!(h.contains("<th><div class=\"tc\">b</div></th>"), "{h}");
    let max = syntax::MAX_COLUMN;
    assert!(
        h.contains(&format!(
            "<td><div class=\"tc\" style=\"width:{max}px\">z</div></td>"
        )),
        "{h}"
    );
    assert!(!h.contains("widths"), "{h}");
    // Only the line right above a table, on a line of its own, read
    // strictly: the same as the editor.
    for src in [
        "<!-- widths: 120 -->\n\n| a |\n| --- |\n",
        "  <!-- widths: 120 -->\n| a |\n| --- |\n",
        "> <!-- widths: 120 -->\n| a |\n| --- |\n",
        "<!-- widths:\n120 -->\n| a |\n| --- |\n",
        "<!-- widths: 120px -->\n| a |\n| --- |\n",
        "<!-- widths: 120; color: red -->\n| a |\n| --- |\n",
    ] {
        let h = render(src);
        assert!(!h.contains("style="), "{src:?}: {h}");
    }
}

#[test]
fn table_cells_hold_their_text_in_a_block_with_the_columns_alignment() {
    let h = render("| a | b | c |\n| --- | :-: | --: |\n| x **y** | 2 | 3 |\n| z |\n");
    // (The first header cell says where the table is in the note.)
    assert!(
        h.contains("<th><div class=\"tc\" data-table=\"0\">a</div></th>"),
        "{h}"
    );
    assert!(h.contains("<div class=\"tc ac\">b</div>"), "{h}");
    assert!(h.contains("<div class=\"tc ar\">c</div>"), "{h}");
    assert!(
        h.contains("<td><div class=\"tc\">x <strong>y</strong></div></td>"),
        "{h}"
    );
    // Every row starts at the first column again.
    assert!(h.contains("<div class=\"tc ac\">2</div>"), "{h}");
    assert!(h.contains("<td><div class=\"tc\">z</div></td>"), "{h}");
    // (A short row is filled up with empty cells.)
    assert_eq!(h.matches("<div class=\"tc").count(), 9, "{h}");
    // A line break in a cell, as the editor shows it; `</br>` is dropped.
    let h = render("| a | b |\n| --- | --- |\n| foo<br>bar | c</br>d |\n");
    assert!(h.contains("<div class=\"tc\">foo<br>bar</div>"), "{h}");
    assert!(h.contains("<div class=\"tc\">cd</div>"), "{h}");
}

#[test]
fn email_autolinks_are_mail_links_not_notes() {
    let h = render("write to <ana@example.org>");
    assert!(h.contains("href=\"mailto:ana@example.org\""), "{h}");
    assert!(!h.contains("data-create"), "{h}");
}

#[test]
fn only_web_and_mail_links_are_external() {
    for ok in ["https://x.org", " HTTP://x.org/a?b", "mailto:a@b.c"] {
        assert!(safe_external(ok), "{ok}");
    }
    for bad in [
        "javascript:alert(1)",
        " JavaScript:alert(1)",
        "data:text/html,<script>",
        "file:///etc/passwd",
        "vbscript:x",
        "ms-settings:",
        "steam://run/1",
        "//evil.example",
        "",
    ] {
        assert!(!safe_external(bad), "{bad}");
    }
}

#[test]
fn tags_are_what_the_index_finds() {
    // After a comma too; a `/` at the end isn't part of the tag.
    let h = render("a,#tag #work/ x#no (#p) #12 #a/b/.\n");
    assert!(
        h.contains("a,<a class=\"tg\" data-tag=\"tag\">#tag</a> "),
        "{h}"
    );
    assert!(
        h.contains("<a class=\"tg\" data-tag=\"work\">#work</a>/ "),
        "{h}"
    );
    assert!(h.contains("(<a class=\"tg\" data-tag=\"p\">#p</a>)"), "{h}");
    assert!(
        h.contains("<a class=\"tg\" data-tag=\"a/b\">#a/b</a>/."),
        "{h}"
    );
    assert_eq!(h.matches("class=\"tg\"").count(), 4, "{h}");
}

#[test]
fn wiki_tasks_tags_code() {
    let h = render(
        "- [ ] todo #home\n\n[[Known]] [[Missing]]\n\n![[pic.png]]\n\n```rust\nfn x() {}\n```\n",
    );
    assert!(h.contains("data-task=\"0\""));
    assert!(h.contains("data-tag=\"home\""));
    assert!(h.contains("data-note=\"id1\""));
    assert!(h.contains("data-create=\"Missing\""));
    assert!(h.contains("data-att=\"a1\""));
    assert!(h.contains("class=\"kw\""));
}

#[test]
fn a_public_page_shows_what_it_cannot_find_as_text() {
    let note = |_: &str| None;
    let att = |t: &str| (t == "f1.png").then(|| "f1".to_string());
    let h = to_html(
        "[[Elsewhere]] ![[Sketch]] ![[f1.png]]",
        &Ctx {
            public: true,
            ..Ctx::new(&note, &att)
        },
    );
    assert!(!h.contains("data-create"), "{h}");
    assert!(!h.contains("missing"), "{h}");
    assert!(h.contains("<a class=\"wl-text\">Elsewhere</a>"), "{h}");
    assert!(h.contains("data-att=\"f1\""), "{h}");
}

#[test]
fn videos_and_audio_play() {
    let note = |_: &str| None;
    let att = |t: &str| match t {
        "Trips/Tram.MP4" => Some("v1".to_string()),
        "memo.m4a" => Some("a1".to_string()),
        _ => None,
    };
    let h = to_html(
        "![[Trips/Tram.MP4]]\n\n![memo](memo.m4a)\n\n![](https://e.org/x.mp4)\n",
        &Ctx::new(&note, &att),
    );
    assert!(
        h.contains("<video class=\"att\" data-att=\"v1\" controls preload=\"metadata\"></video>"),
        "{h}"
    );
    assert!(
        h.contains("<audio class=\"att\" data-att=\"a1\" controls preload=\"metadata\"></audio>"),
        "{h}"
    );
    // A video elsewhere on the web is a link, as an image there is: not loaded.
    assert!(
        h.contains("class=\"extimg\" href=\"https://e.org/x.mp4\""),
        "{h}"
    );
}

/// The text of a block's `code` element (tags removed, entities decoded).
fn code_text(h: &str) -> String {
    let a = h.find("<code>").unwrap() + 6;
    let b = h[a..].find("</code>").unwrap() + a;
    let mut t = String::new();
    let mut tag = false;
    for c in h[a..b].chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => t.push(c),
            _ => {}
        }
    }
    t.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[test]
fn code_blocks_with_options() {
    let src = "```bash title=search_keys.sh hl=2\n#!/bin/bash\nfor u in a b; do\n\n  echo \"$u\"\ndone\n```\n";
    let h = render(src);
    assert!(
        h.contains("<span class=\"code-title\">search_keys.sh</span>"),
        "{h}"
    );
    assert!(h.contains("<span class=\"code-lang\">bash</span>"));
    assert!(h.contains("class=\"code-copy\""));
    assert_eq!(h.matches("class=\"cl chl\"").count(), 1);
    assert_eq!(h.matches("<span class=\"cl").count(), 5);
    assert!(!h.contains("nonum"));
    // Copying takes the text of the code element: exactly the code.
    assert_eq!(
        code_text(&h),
        "#!/bin/bash\nfor u in a b; do\n\n  echo \"$u\"\ndone"
    );

    let h = render("```python ln=false\nx = 1\n```\n");
    assert!(h.contains("codeblock nonum"));
    assert!(!h.contains("code-title"));
    let h = render("```\nplain <b>\n```\n\n    indented\n");
    assert_eq!(h.matches("codeblock bare").count(), 2);
    assert!(h.contains("plain &lt;b&gt;"));
    // The title is text, never markup.
    let h = render("```html title=\"<img src=x onerror=alert(1)>\"\n<p>\n```\n");
    assert!(!h.contains("<img"), "{h}");
    assert!(h.contains("&lt;img src=x onerror=alert(1)&gt;"));
}

#[test]
fn indentation_guides_in_the_reading_view() {
    let h = render("```yaml\na:\n  b:\n\n    c: 1\nd: 2\n```\n");
    assert_eq!(h.matches("class=\"igs ig1 iu2\"").count(), 2, "{h}");
    assert_eq!(h.matches("class=\"igs ig2 iu2\"").count(), 1, "{h}");
    assert!(!h.contains("data-w"));
    assert_eq!(code_text(&h), "a:\n  b:\n\n    c: 1\nd: 2");
    let h = render("```yaml vl=false\na:\n  b: 1\n```\n");
    assert!(!h.contains("igs"), "{h}");
    // Indentation and text in their own parts (wrapped rows start under the text).
    assert!(
        h.contains("<span class=\"ind\">  </span><span class=\"lc\">"),
        "{h}"
    );
    assert!(!h.contains("nowrap"));
    assert!(render("```yaml wrap=false\na\n```\n").contains("codeblock nowrap"));
    assert!(render("```yaml wrap\na\n```\n").contains("codeblock wrap"));
}

#[test]
fn callouts() {
    // GitHub's alerts: the type's name is the title.
    let h = render("> [!NOTE]\n> Useful *information*.\n");
    assert_eq!(
        h,
        "<div class=\"callout callout-note\"><div class=\"co-title\"><span class=\"co-icon\"></span>\
         <span class=\"co-name\">Note</span></div><div class=\"co-body\">\n<p>Useful <em>information</em>.</p>\n\
         </div></div>"
    );
    // Obsidian's: any case, a title with Markdown, text without markers.
    let h = render("> [!Warning] Mind **the** [[Known|gap]]\nlazy text\n>\n> - [ ] item\n");
    assert!(
        h.starts_with("<div class=\"callout callout-warning\">"),
        "{h}"
    );
    assert!(
        h.contains("<span class=\"co-name\">Mind <strong>the</strong> <a class=\"wl\" href=\"#\" data-note=\"id1\">gap</a></span></div>"),
        "{h}"
    );
    assert!(
        h.contains("<div class=\"co-body\">\n<p>lazy text</p>"),
        "{h}"
    );
    assert!(h.contains("data-task=\"3\""), "{h}");
    assert!(!h.contains("[!") && !h.contains("blockquote"), "{h}");
    // Folding: open or closed at first; aliases and unknown types.
    let h = render("> [!faq]- Why?\n> Because.\n\n> [!tldr]+\n\n> [!recipe] Soup\n");
    assert!(
        h.contains("<details class=\"callout callout-question\"><summary class=\"co-title\"><span class=\"co-icon\"></span><span class=\"co-name\">Why?</span></summary>"),
        "{h}"
    );
    assert!(
        h.contains("<details class=\"callout callout-abstract\" open>"),
        "{h}"
    );
    assert!(
        h.contains(
            "<span class=\"co-name\">Tldr</span></summary><div class=\"co-body\"></div></details>"
        ),
        "{h}"
    );
    assert!(h.contains("callout callout-note\"><div class=\"co-title\"><span class=\"co-icon\"></span><span class=\"co-name\">Soup</span>"), "{h}");
    // Nested.
    let h = render("> [!info]\n> > [!bug] Inner\n> > x\n>\n> after\n");
    assert!(
        h.contains("<div class=\"co-body\"><div class=\"callout callout-bug\">"),
        "{h}"
    );
    assert!(
        h.contains(
            "Inner</span></div><div class=\"co-body\">\n<p>x</p>\n</div></div>\n<p>after</p>"
        ),
        "{h}"
    );
    // Elements across the title's line end are closed and opened again.
    let h = render("> [!tip] **a ==b\n> c== d** [x\n> y](https://e.org)\n");
    assert!(
        h.contains(
            "<strong>a ==b</strong></span></div><div class=\"co-body\">\n<p><strong>c== d</strong>"
        ),
        "{h}"
    );
    let h = render("> [!tip] [x\n> y](https://e.org)\n");
    assert_eq!(h.matches("<a ").count(), 2, "{h}");
    assert_eq!(h.matches("</a>").count(), 2, "{h}");
    // Not callouts: not on the quote's first line, not a type, a link.
    for not in [
        "> a\n> [!note]",
        ">\n> [!note]",
        "> [!no te]",
        "> [!note](https://e.org)",
        "> \\[!note]",
    ] {
        let h = render(not);
        assert!(
            h.contains("<blockquote>") && !h.contains("callout"),
            "{not:?}: {h}"
        );
    }
    // The title is text: a type can't inject markup.
    let h = render("> [!x\"onclick=1]\n> [!<b>] t\n");
    assert!(!h.contains("callout") && !h.contains("onclick=1\""), "{h}");
}

fn render_with(s: &str, comments: &[Highlight], offsets: bool) -> String {
    let note = |t: &str| (t == "Known").then(|| "id1".to_string());
    let att = |_: &str| None;
    to_html(
        s,
        &Ctx {
            comments,
            offsets,
            ..Ctx::new(&note, &att)
        },
    )
}

fn hl(start: usize, end: usize, id: &str) -> Highlight {
    Highlight {
        start,
        end,
        id: id.into(),
        open: false,
    }
}

/// The text of every `data-o` element with its offset, as a browser
/// would read it (entities decoded).
fn offsets(h: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for part in h.split("data-o=\"").skip(1) {
        let (n, rest) = part.split_once('"').unwrap();
        let text = rest[1..].split('<').next().unwrap();
        let text = text
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&");
        out.push((n.parse().unwrap(), text));
    }
    out
}

#[test]
fn dates_read_as_their_label() {
    let label = |d: Date| format!("day {}", d.day);
    let note = |_: &str| None;
    let h = to_html(
        "Due @2026-10-23, `@2026-10-24` me@2026-10-25 **@2026-10-26**",
        &Ctx {
            date_label: &label,
            ..Ctx::new(&note, &note)
        },
    );
    assert!(
        h.contains(
            "Due <time class=\"date\" datetime=\"2026-10-23\" title=\"2026-10-23\">day 23</time>, "
        ),
        "{h}"
    );
    assert!(
        h.contains("<code>@2026-10-24</code>") && h.contains("me@2026-10-25"),
        "{h}"
    );
    assert!(
        h.contains("<strong><time class=\"date\" datetime=\"2026-10-26\""),
        "{h}"
    );
    // A comment on it highlights the label; no offset (it isn't the source).
    let src = "On @2026-10-23 ok";
    let h = render_with(src, &[hl(3, 14, "t")], true);
    assert!(h.contains("<time class=\"date\" datetime=\"2026-10-23\" title=\"2026-10-23\"><span class=\"cmt\" data-thread=\"t\">2026-10-23</span></time>"), "{h}");
}

#[test]
fn comment_threads_are_highlighted_in_the_reading_view() {
    let src = "Buy **milk** and bread, #home `x`\n\n# Title";
    // "milk** and bread" (6..22, across the bold) and "Title" (37..42).
    let h = render_with(src, &[hl(6, 22, "t1"), hl(37, 42, "t2")], false);
    assert!(
        h.contains("<strong><span class=\"cmt\" data-thread=\"t1\">milk</span></strong><span class=\"cmt\" data-thread=\"t1\"> and bread</span>, "),
        "{h}"
    );
    assert!(
        h.contains("<h1 data-h=\"0\"><span class=\"cmt\" data-thread=\"t2\">Title</span></h1>"),
        "{h}"
    );
    // Open, nested and across a tag.
    let h = render_with(
        "ab #tag cd",
        &[
            Highlight {
                open: true,
                ..hl(0, 9, "o")
            },
            hl(1, 2, "i"),
        ],
        false,
    );
    assert!(h.contains("<span class=\"cmt cmt-open\" data-thread=\"o\">a</span><span class=\"cmt\" data-thread=\"i\">b</span>"), "{h}");
    assert!(
        h.contains(
            "data-tag=\"tag\"><span class=\"cmt cmt-open\" data-thread=\"o\">#tag</span></a>"
        ),
        "{h}"
    );
    // Without highlights and offsets, nothing changes.
    assert_eq!(render_with(src, &[], false), render(src));
    // Ids are escaped.
    let h = render_with("abc", &[hl(0, 1, "\"><b>")], false);
    assert!(!h.contains("<b>"), "{h}");
}

#[test]
fn text_says_where_it_is_in_the_source() {
    let src = "A *b* [c](https://e.org) `d` ==e== \\* &amp; [[Known]]\n\n> [!note] T\n> u";
    let h = render_with(src, &[], true);
    for (at, text) in offsets(&h) {
        assert_eq!(&src[at..at + text.len()], text, "{h}");
    }
    let found: Vec<String> = offsets(&h).into_iter().map(|(_, t)| t).collect();
    for t in ["A ", "b", "c", "d", "e", "T", "u"] {
        assert!(found.iter().any(|f| f == t), "{t}: {found:?}");
    }
    // The escaped star, the character after its backslash.
    assert!(found.iter().any(|f| f.starts_with('*')), "{found:?}");
    // An entity isn't the source character for character: no offset.
    assert!(!found.iter().any(|f| f.contains('&')), "{found:?}");
    // Highlighted text has one too.
    let h = render_with("one two", &[hl(4, 7, "t")], true);
    assert!(h.contains("<span data-o=\"0\">one </span><span class=\"cmt\" data-thread=\"t\" data-o=\"4\">two</span>"), "{h}");
}

#[test]
fn comments_span_lines_in_the_reading_view() {
    let h = render("```c\n/* one\ntwo */ int x;\n```\n");
    assert!(h.contains("<span class=\"cm\">two */</span>"), "{h}");
    assert!(h.contains("<span class=\"ty\">int</span>"), "{h}");
}
