use super::langs::LANGS;
use super::*;
use crate::syntax::classes;

/// `(text, classes)` runs of a highlighted line, unstyled text left out.
fn runs(line: &str, lang: &str, carry: Carry) -> (Vec<(String, String)>, Carry) {
    let mut flags = vec![0; line.len()];
    let after = highlight(line, lang, carry, &mut flags);
    assert_eq!(after, carry_after(line, lang, carry), "carry_after agrees");
    let mut out: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < line.len() {
        let mut j = i + line[i..].chars().next().unwrap().len_utf8();
        while j < line.len() && flags[j] == flags[i] {
            j += 1;
        }
        if flags[i] != 0 {
            out.push((line[i..j].to_string(), classes(flags[i])));
        }
        i = j;
    }
    (out, after)
}

fn tokens(line: &str, lang: &str) -> Vec<(String, String)> {
    runs(line, lang, Carry::None).0
}

fn has(t: &[(String, String)], text: &str, class: &str) -> bool {
    t.iter().any(|(a, b)| a == text && b == class)
}

#[test]
fn parses_fence_options() {
    let i = FenceInfo::parse("bash title=search_keys_web01.sh");
    assert_eq!(i.lang, "bash");
    assert_eq!(i.title.as_deref(), Some("search_keys_web01.sh"));
    assert!(i.numbers);
    assert!(i.hl.is_empty());

    let i = FenceInfo::parse("powershell title=exec.ps1 hl=15");
    assert_eq!(i.lang, "powershell");
    assert!(i.highlighted(15) && !i.highlighted(14));

    let i = FenceInfo::parse(r#"python title:"my script.py" hl:1-3,7 ln:false"#);
    assert_eq!(i.title.as_deref(), Some("my script.py"));
    assert_eq!(i.hl, vec![(1, 3), (7, 7)]);
    assert!(!i.numbers);
    assert!(i.guides);
    assert!(!FenceInfo::parse("yaml vl=false").guides);
    assert!(!FenceInfo::parse("yaml guides:off").guides);
    assert!(FenceInfo::parse("yaml vl=true").guides);
    assert_eq!(FenceInfo::parse("yaml").wrap, None);
    assert_eq!(FenceInfo::parse("yaml wrap=false").wrap, Some(false));
    assert_eq!(FenceInfo::parse("yaml wrap:true").wrap, Some(true));
    assert_eq!(FenceInfo::parse("yaml unwrap").wrap, Some(false));
    assert_eq!(FenceInfo::parse("yaml wrap").wrap, Some(true));
    assert_eq!(FenceInfo::parse("yaml wrap").lang, "yaml");
    let bare = FenceInfo::parse("nowrap title=x");
    assert_eq!((bare.lang.as_str(), bare.wrap), ("", Some(false)));
    assert!(i.highlighted(2) && i.highlighted(7) && !i.highlighted(4));

    let i = FenceInfo::parse("c++ unknown=1 hl={2,4} ln=true");
    assert_eq!(i.lang, "c++");
    assert_eq!(i.hl, vec![(2, 2), (4, 4)]);
    assert!(i.numbers);

    // Options without a language; nonsense is ignored.
    let i = FenceInfo::parse("title=notes.txt hl=x,5-3,9");
    assert_eq!(i.lang, "");
    assert_eq!(i.title.as_deref(), Some("notes.txt"));
    assert_eq!(i.hl, vec![(9, 9)]);
    assert_eq!(FenceInfo::parse(""), FenceInfo::default());
    assert_eq!(
        FenceInfo::parse("title=\"unclosed").title.as_deref(),
        Some("unclosed")
    );
}

#[test]
fn the_header_escapes_its_text() {
    let i = FenceInfo::parse(r#"html title="<b>&x</b>""#);
    let h = head_html(&i, true);
    assert!(h.contains("&lt;b&gt;&amp;x&lt;/b&gt;"));
    assert!(!h.contains("<b>"));
    assert!(h.contains("code-copy"));
    assert!(!h.contains("tabindex"));
    assert!(head_html(&i, false).contains("tabindex=\"-1\""));
}

#[test]
fn rust() {
    let t = tokens("let s: &'a str = \"hi\"; // done", "rust");
    assert!(has(&t, "let", "kw"));
    assert!(has(&t, "'a", "me"));
    assert!(has(&t, "str", "ty"));
    assert!(has(&t, "\"hi\"", "st"));
    assert!(has(&t, "// done", "cm"));
    let t = tokens("println!(\"{}\", MAX + Some(1)); let c = 'x';", "rs");
    assert!(has(&t, "println!", "fn"));
    assert!(has(&t, "MAX", "co"));
    assert!(has(&t, "Some", "fn"));
    assert!(has(&t, "1", "nu"));
    assert!(has(&t, "'x'", "st"));
    let t = tokens("#[derive(Debug)] struct A;", "rust");
    assert!(has(&t, "#[derive(Debug)]", "me"));
    assert!(has(&t, "A", "ty"));
}

#[test]
fn block_comments_and_strings_span_lines() {
    let (t, c) = runs("int x = 1; /* start", "c", Carry::None);
    assert!(has(&t, "/* start", "cm"));
    assert_eq!(c, Carry::Comment(0));
    let (t, c) = runs("still a comment", "c", c);
    assert_eq!(t, vec![("still a comment".into(), "cm".into())]);
    let (t, c) = runs("end */ return 0;", "c", c);
    assert!(has(&t, "end */", "cm"));
    assert!(has(&t, "return", "kw"));
    assert_eq!(c, Carry::None);

    let (_, c) = runs("doc = \"\"\"Hello", "python", Carry::None);
    assert!(matches!(c, Carry::Str(_)));
    let (t, c) = runs("def not_code(): \"\"\" + x", "python", c);
    assert!(has(&t, "def not_code(): \"\"\"", "st"));
    assert_eq!(c, Carry::None);

    // A single-line string doesn't run into the next line.
    assert_eq!(runs("x = \"open", "python", Carry::None).1, Carry::None);
    // Plain text carries nothing.
    assert_eq!(carry_after("/* x", "text", Carry::None), Carry::None);
}

#[test]
fn shell() {
    let t = tokens("for k in \"id_rsa\" \"id_ed25519\"; do", "bash");
    assert!(has(&t, "for", "kw"));
    assert!(has(&t, "in", "kw"));
    assert!(has(&t, "\"id_rsa\"", "st"));
    assert!(has(&t, "do", "kw"));
    let t = tokens(
        "    response=$(curl -s -w \"%{http_code}\" \"$pt\" -o /dev/null)",
        "bash",
    );
    assert!(has(&t, "=$(", "op"));
    assert!(has(&t, "curl", "fn"));
    assert!(!t.iter().any(|(a, _)| a == "-s"));
    let t = tokens(
        "if [ \"$response\" -ne 404 ]; then echo OK | tee log # note",
        "sh",
    );
    assert!(has(&t, "-ne", "op"));
    assert!(has(&t, "404", "nu"));
    assert!(has(&t, "then", "kw"));
    assert!(has(&t, "echo", "fn"));
    assert!(has(&t, "tee", "fn"));
    assert!(has(&t, "# note", "cm"));
    let t = tokens("echo $HOME ${USER} $1 a#b", "zsh");
    assert!(has(&t, "$HOME", "va"));
    assert!(has(&t, "${USER}", "va"));
    assert!(has(&t, "$1", "va"));
    assert!(
        !t.iter().any(|(a, _)| a.contains('#')),
        "a#b is not a comment"
    );
    // A continued line is not a new command.
    let (_, c) = runs("sudo apt-get install \\", "bash", Carry::None);
    assert_eq!(c, Carry::Cont);
    let (t, _) = runs("  curl git", "bash", c);
    assert!(t.is_empty(), "{t:?}");
    // Strings span lines.
    assert!(matches!(
        runs("echo 'one", "bash", Carry::None).1,
        Carry::Str(_)
    ));
}

#[test]
fn console_highlights_commands_not_output() {
    let t = tokens("$ ls -la /tmp", "console");
    assert!(has(&t, "$", "me"));
    assert!(has(&t, "ls", "fn"));
    assert!(tokens("total 0 for if", "console").is_empty());
}

#[test]
fn powershell() {
    let t = tokens("$enableSSL = $false", "powershell");
    assert!(has(&t, "$enableSSL", "va"));
    assert!(has(&t, "=", "op"));
    assert!(has(&t, "$false", "co"));
    let t = tokens("If ($String -Match $IPregex) {$Matches.Address}", "ps1");
    assert!(has(&t, "If", "kw"));
    assert!(has(&t, "-Match", "op"));
    assert!(has(&t, "$Matches", "va"));
    let t = tokens(
        "Clear-DnsClientCache; Get-ChildItem -Path $env:TEMP",
        "pwsh",
    );
    assert!(has(&t, "Clear-DnsClientCache", "fn"));
    assert!(has(&t, "Get-ChildItem", "fn"));
    assert!(has(&t, "-Path", "pr"));
    assert!(has(&t, "$env:TEMP", "va"));
    let t = tokens(
        "Function ExtractValidIPAddress([string]$String){ #$password = 1",
        "powershell",
    );
    assert!(has(&t, "Function", "kw"));
    assert!(has(&t, "ExtractValidIPAddress", "fn"));
    assert!(has(&t, "string", "ty"));
    assert!(has(&t, "#$password = 1", "cm"));
    let t = tokens("$port = 110", "powershell");
    assert!(has(&t, "110", "nu"));
    let (_, c) = runs("<# a block", "powershell", Carry::None);
    assert_eq!(c, Carry::Comment(0));
}

#[test]
fn data_languages() {
    let t = tokens("  - name: \"x\" # c", "yaml");
    assert!(has(&t, "-", "op"));
    assert!(has(&t, "name", "pr"));
    assert!(has(&t, "\"x\"", "st"));
    assert!(has(&t, "# c", "cm"));
    assert!(has(&tokens("enabled: Yes", "yml"), "Yes", "co"));
    let t = tokens("{\"a\": [1, true, null], \"b\": \"c\"}", "json");
    assert!(has(&t, "\"a\"", "pr"));
    assert!(has(&t, "\"b\"", "pr"));
    assert!(has(&t, "\"c\"", "st"));
    assert!(has(&t, "true", "co"));
    assert!(has(&t, "1", "nu"));
    let t = tokens("[server.http] # x", "toml");
    assert!(has(&t, "[server.http]", "ty"));
    let t = tokens("port = 8080", "toml");
    assert!(has(&t, "port", "pr"));
    assert!(has(&t, "8080", "nu"));
    let t = tokens("; comment", "ini");
    assert!(has(&t, "; comment", "cm"));
}

#[test]
fn web_languages() {
    let t = tokens(
        "<a href=\"/x\" class='y'>Tom &amp; Jerry</a> <!-- c -->",
        "html",
    );
    assert!(has(&t, "a", "kw"));
    assert!(has(&t, "href", "pr"));
    assert!(has(&t, "\"/x\"", "st"));
    assert!(has(&t, "&amp;", "co"));
    assert!(has(&t, "<!-- c -->", "cm"));
    let (_, c) = runs("<img src=\"a.png\"", "html", Carry::None);
    assert_eq!(c, Carry::Tag);
    let (t, c) = runs("     alt=\"x\">text", "html", c);
    assert!(has(&t, "alt", "pr"));
    assert_eq!(c, Carry::None);

    let t = tokens(".btn, #main {", "css");
    assert!(has(&t, ".btn", "ty"));
    assert!(has(&t, "#main", "ty"));
    let t = tokens("  color: #fff !important; margin: 0 4px;", "css");
    assert!(has(&t, "color", "pr"));
    assert!(has(&t, "#fff", "nu"));
    assert!(has(&t, "!important", "kw"));
    assert!(has(&t, "margin", "pr"));
    assert!(has(&t, "4px", "nu"));
    assert!(has(
        &tokens("@media (max-width: 600px) {", "css"),
        "@media",
        "kw"
    ));

    let t = tokens("const x = await fetch(`/api/${id}`);", "ts");
    assert!(has(&t, "const", "kw"));
    assert!(has(&t, "fetch", "fn"));
    assert!(has(&t, "`/api/${id}`", "st"));
}

#[test]
fn other_languages() {
    let t = tokens("FROM rust:1.94 AS build", "dockerfile");
    assert!(has(&t, "FROM", "kw"));
    assert!(has(&t, "AS", "kw"));
    let t = tokens("RUN cargo build --release && strip app", "Dockerfile");
    assert!(has(&t, "RUN", "kw"));
    assert!(has(&t, "cargo", "fn"));
    assert!(has(&t, "strip", "fn"));
    let t = tokens("build: deps", "make");
    assert!(has(&t, "build", "fn"));
    let t = tokens("CC := gcc $(FLAGS)", "makefile");
    assert!(has(&t, "CC", "pr"));
    assert!(has(&t, "$(FLAGS)", "va"));
    assert!(has(&tokens("\tgcc -o app main.c", "make"), "gcc", "fn"));
    assert!(has(&tokens("+added", "diff"), "+added", "ins"));
    assert!(has(&tokens("-removed", "diff"), "-removed", "del"));
    assert!(has(&tokens("@@ -1 +1 @@", "patch"), "@@ -1 +1 @@", "kw"));
    let t = tokens("SELECT id FROM users WHERE n = 'x' -- c", "sql");
    assert!(has(&t, "SELECT", "kw"));
    assert!(has(&t, "'x'", "st"));
    assert!(has(&t, "-- c", "cm"));
    assert!(has(&tokens("@dataclass", "python"), "@dataclass", "me"));
    assert!(has(&tokens("#include <stdio.h>", "c"), "<stdio.h>", "st"));
    assert!(has(&tokens("#include <stdio.h>", "c"), "#include", "me"));
}

#[test]
fn plain_and_unknown_languages() {
    assert!(tokens("don't \"quote\" // 42", "").is_empty());
    assert!(tokens("don't \"quote\" // 42", "text").is_empty());
    // Unknown: strings, numbers, comments only at a word's start.
    let t = tokens("url = \"https://x\" 42 // c", "unknownlang");
    assert!(has(&t, "\"https://x\"", "st"));
    assert!(has(&t, "42", "nu"));
    assert!(has(&t, "// c", "cm"));
    assert!(tokens("don't stop", "unknownlang").is_empty());
    // Names match whatever their case.
    assert!(has(&tokens("fn x()", "Rust"), "fn", "kw"));
}

/// The guides of every line of `code`.
fn guides(code: &str) -> Vec<(u8, u8)> {
    let lines: Vec<&str> = code.split('\n').collect();
    let mut st = Indent::default();
    (0..lines.len())
        .map(|i| {
            let (g, next) = st.line(lines[i], lines.get(i + 1).copied());
            st = next;
            g
        })
        .collect()
}

#[test]
fn indentation_guides() {
    // The script from the screenshots: four spaces a level.
    let bash = "#!/bin/bash\n\nfor u in a b; do\n    echo $u\n    for k in x y; do\n        if true; then\n            echo OK\n        fi\n    done\ndone";
    let g: Vec<u8> = guides(bash).iter().map(|g| g.0).collect();
    assert_eq!(g, vec![0, 0, 0, 1, 1, 2, 3, 2, 1, 0]);
    assert!(
        guides(bash)
            .iter()
            .all(|&(n, u)| n == 0 && u == 0 || u == 4)
    );
    // Two spaces a level (YAML); a tab is a level of four.
    assert_eq!(guides("a:\n  b:\n    c: 1"), vec![(0, 0), (1, 2), (2, 2)]);
    assert_eq!(
        guides("f {\n\tg {\n\t\tx\n\t}\n}"),
        vec![(0, 0), (1, 4), (2, 4), (1, 4), (0, 0)]
    );
    // A blank line keeps the guides the lines around it share.
    assert_eq!(
        guides("def a():\n    x = 1\n\n    y = 2\n\ndef b():"),
        vec![(0, 0), (1, 4), (1, 4), (1, 4), (0, 0), (0, 0)]
    );
    // A deeper first indentation is corrected by a shallower one later.
    assert_eq!(guides("a\n        b\n    c"), vec![(0, 0), (1, 8), (1, 4)]);
    // One space is not a level of its own.
    assert_eq!(guides("a\n b\n   c"), vec![(0, 0), (1, 2), (2, 2)]);
    assert_eq!(guides_html((0, 0), true), "");
    assert_eq!(
        guides_html((2, 4), false),
        "<span class=\"igs ig2 iu4\"></span>"
    );
    assert!(guides_html((2, 4), true).contains("data-w"));
}

#[test]
fn every_byte_is_kept_and_nothing_panics() {
    let samples = [
        "",
        "'",
        "\"",
        "\\",
        "$",
        "${",
        "$(",
        "#[",
        "'\\",
        "<",
        "<!--",
        "&",
        "-",
        "@",
        "r#\"",
        "日本語 'é' \"€\" $é",
        "`",
        "/*",
        "\t\tgcc",
        "[",
        "]",
        "!",
        "!imp",
    ];
    for (names, _) in LANGS {
        for name in names.iter().take(1) {
            for s in samples {
                for carry in [
                    Carry::None,
                    Carry::Comment(0),
                    Carry::Str(0),
                    Carry::Str(9),
                    Carry::Tag,
                    Carry::Cont,
                ] {
                    let mut f = vec![0; s.len()];
                    highlight(s, name, carry, &mut f);
                    carry_after(s, name, carry);
                }
            }
        }
    }
}
