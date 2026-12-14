use super::*;
use crate::engine::VaultMeta;
use crate::keys::{VaultKey, VaultKeyring};
use crate::protocol::Role;

const N: EntryKind = EntryKind::Note;
const A: EntryKind = EntryKind::Attachment;
const D: EntryKind = EntryKind::Drawing;

fn account() -> AccountSecret {
    AccountSecret::generate()
}

fn sample() -> PublicNote {
    PublicNote {
        v: COPY_VERSION,
        title: "Plans".into(),
        icon: Some("🌱".into()),
        picture: None,
        text: "# Plans\n\nHello".into(),
        files: BTreeMap::new(),
        gone: false,
        published_at: 1,
    }
}

#[test]
fn the_id_is_derived_from_the_public_key() {
    let k = LinkKeys::generate();
    assert_eq!(k.id(), link_id(&k.verify_key()));
    assert!(valid_link_id(&k.id()));
    assert_ne!(k.id(), LinkKeys::generate().id());
}

#[test]
fn the_envelope_opens_only_for_its_person_note_and_link() {
    let (a, other) = (account(), account());
    let k = LinkKeys::generate();
    let id = k.id();
    let env = k.seal(&a, "u", "v", "o");
    let back = LinkKeys::open(&a, "u", "v", "o", &id, &env).unwrap();
    assert_eq!(back.fragment(), k.fragment());
    assert_eq!(back.verify_key(), k.verify_key());
    for (acc, u, v, o, i) in [
        (&other, "u", "v", "o", id.as_str()),
        (&a, "x", "v", "o", id.as_str()),
        (&a, "u", "x", "o", id.as_str()),
        (&a, "u", "v", "x", id.as_str()),
        (&a, "u", "v", "o", "00000000000000000000000000000000"),
    ] {
        assert_eq!(
            LinkKeys::open(acc, u, v, o, i, &env).unwrap_err(),
            PublicError::Decrypt
        );
    }
}

#[test]
fn a_reader_opens_a_copy_and_its_files() {
    let k = LinkKeys::generate();
    let (fid, fct) = k.seal_file(b"picture bytes");
    assert_eq!(fid, file_id(&fct));
    assert!(valid_file_id(&fid));
    let mut note = sample();
    note.files.insert(
        fid.clone(),
        PublicFile {
            name: "a.png".into(),
            mime: "image/png".into(),
            size: 13,
            of: "att".into(),
        },
    );
    let sealed = k.seal_copy(&note);
    let (id, fragment) = parse_address(&k.address("https://n.example/")).unwrap();
    assert_eq!(id, k.id());
    let r = Reader::new(&id, &fragment.unwrap()).unwrap();
    let got = r
        .open_copy(&k.verify_key(), &sealed.copy, &sealed.signature)
        .unwrap();
    assert_eq!(got, note);
    assert_eq!(r.open_file(&fid, &fct).unwrap(), b"picture bytes");
}

#[test]
fn nobody_but_the_links_keys_makes_a_copy_it_shows() {
    let k = LinkKeys::generate();
    let r = k.reader();
    let good = k.seal_copy(&sample());
    // Someone with only the link (the read key) signs with a key of
    // their own: its id isn't the link's.
    let forger = LinkKeys {
        read: k.read,
        sign: crypto::random_bytes(),
    };
    let forged = forger.seal_copy(&sample());
    assert_eq!(
        r.open_copy(&forger.verify_key(), &forged.copy, &forged.signature)
            .unwrap_err(),
        PublicError::WrongKey
    );
    // …nor with the link's public key.
    assert_eq!(
        r.open_copy(&k.verify_key(), &forged.copy, &forged.signature)
            .unwrap_err(),
        PublicError::Signature
    );
    // A copy changed, or another link's copy, doesn't check out.
    let mut changed = good.copy.clone();
    let last = changed.len() - 1;
    changed[last] ^= 1;
    assert_eq!(
        r.open_copy(&k.verify_key(), &changed, &good.signature)
            .unwrap_err(),
        PublicError::Signature
    );
    let other = LinkKeys::generate();
    let theirs = other.seal_copy(&sample());
    assert_eq!(
        r.open_copy(&other.verify_key(), &theirs.copy, &theirs.signature)
            .unwrap_err(),
        PublicError::WrongKey
    );
    // The right signature, the wrong read key.
    let wrong = Reader::new(&k.id(), &LinkKeys::generate().fragment()).unwrap();
    assert_eq!(
        wrong
            .open_copy(&k.verify_key(), &good.copy, &good.signature)
            .unwrap_err(),
        PublicError::Decrypt
    );
    assert!(verify_copy(&k.id(), &k.verify_key(), &good.copy, &good.signature).is_ok());
}

#[test]
fn files_are_checked_against_their_ids() {
    let k = LinkKeys::generate();
    let r = k.reader();
    let (a, act) = k.seal_file(b"one");
    let (b, bct) = k.seal_file(b"one");
    // Two encryptions of the same file are two files.
    assert_ne!(a, b);
    assert_eq!(r.open_file(&a, &bct).unwrap_err(), PublicError::File);
    let mut t = act.clone();
    t[40] ^= 1;
    assert_eq!(r.open_file(&a, &t).unwrap_err(), PublicError::File);
    // Another link's file, named by its own hash.
    let (c, cct) = LinkKeys::generate().seal_file(b"one");
    assert_eq!(r.open_file(&c, &cct).unwrap_err(), PublicError::File);
    assert_eq!(r.open_file(&a, &act).unwrap(), b"one");
}

#[test]
fn newer_copies_are_refused_and_bad_icons_dropped() {
    let k = LinkKeys::generate();
    let mut n = sample();
    n.v = COPY_VERSION + 1;
    let s = k.seal_copy(&n);
    assert_eq!(
        k.reader()
            .open_copy(&k.verify_key(), &s.copy, &s.signature)
            .unwrap_err(),
        PublicError::Version(COPY_VERSION + 1)
    );
    let mut n = sample();
    n.icon = Some("x".repeat(100));
    let s = k.seal_copy(&n);
    let got = k
        .reader()
        .open_copy(&k.verify_key(), &s.copy, &s.signature)
        .unwrap();
    assert_eq!(got.icon, None);
}

#[test]
fn addresses() {
    let id = "0123456789abcdef0123456789abcdef";
    assert_eq!(
        parse_address(&format!("https://x.example/p/{id}#abc")),
        Some((id.to_string(), Some("abc".to_string())))
    );
    assert_eq!(
        parse_address(&format!(" /p/{id}/ ")),
        Some((id.to_string(), None))
    );
    assert_eq!(parse_address(id), Some((id.to_string(), None)));
    assert_eq!(parse_address("https://x.example/p/nothex#a"), None);
    assert_eq!(parse_address(&id.to_uppercase()), None);
    assert!(Reader::new(id, "too short").is_err());
}

fn vault(entries: &[(&str, &str, EntryKind, &str)]) -> VaultReplica {
    let mut ring = VaultKeyring::new("v");
    ring.insert(1, VaultKey::generate());
    let mut r = VaultReplica::new("v", Role::Owner, ring, VaultMeta::named("V"));
    r.authors = Some(crate::memberlog::Authors::for_tests("v", &[]));
    for (id, path, kind, text) in entries {
        if *kind == A {
            r.index
                .create_with(id, path, *kind, 1, Some(text.len() as u64), None);
        } else {
            r.index.create(id, path, *kind, 1);
        }
        if *kind == N {
            r.notes.entry(id.to_string()).or_default().set_text(text);
        }
    }
    r
}

fn ids(plan: &Plan) -> BTreeMap<String, String> {
    plan.files()
        .iter()
        .map(|f| (f.attachment.clone(), format!("F{}", f.attachment)))
        .collect()
}

#[test]
fn links_are_rewritten_so_no_folder_or_other_name_is_left() {
    let text = "# Plan\n\
        ![[photo.png]] and ![[Work/attachments/report.pdf|the report]]\n\
        [[report.pdf]] [budget](../Money/attachments/budget%20v2.xlsx)\n\
        ![alt text](attachments/photo.png)\n\
        See [[Secret/Acquisitions/TargetCo]] and [[TargetCo|the target]] and [ctx](../Secret/Acquisitions/TargetCo.md).\n\
        ![[Sketch.drawing]] ![[Missing note]] [[Folder/Missing]]\n\
        Jump to [[#Later]] or [[Plan#Later|later]].\n\
        <img src=\"attachments/photo.png\" width=\"40\"> <a href=\"../Secret/Acquisitions/TargetCo.md\">x</a>\n\
        Web: [site](https://example.com) `[[Code/Stays]]`\n\
        ```\n[[Fenced/Stays]]\n```\n";
    let r = vault(&[
        ("n", "Work/Plan.md", N, text),
        ("p", "Work/attachments/photo.png", A, "12345"),
        ("q", "Work/attachments/report.pdf", A, "123"),
        ("b", "Money/attachments/budget v2.xlsx", A, "1"),
        ("t", "Secret/Acquisitions/TargetCo.md", N, "secret"),
        ("d", "Work/Sketch.drawing", D, ""),
    ]);
    let plan = plan(&r, "n").unwrap();
    let files: Vec<&str> = plan.files().iter().map(|f| f.attachment.as_str()).collect();
    assert_eq!(files, ["p", "q", "b"]);
    let copy = plan.finish(&ids(&plan), 5).unwrap();
    assert_eq!(
        copy.text,
        "# Plan\n\
        ![[Fp.png]] and ![[Fq.pdf|the report]]\n\
        [[Fq.pdf|report.pdf]] [budget](Fb.xlsx)\n\
        ![alt text](Fp.png)\n\
        See TargetCo and the target and ctx.\n\
        Sketch Missing note Missing\n\
        Jump to [[#Later]] or [[#Later|later]].\n\
        <img src=\"Fp.png\" width=\"40\"> <a href=\"\">x</a>\n\
        Web: [site](https://example.com) `[[Code/Stays]]`\n\
        ```\n[[Fenced/Stays]]\n```\n"
    );
    for leak in ["Secret", "Acquisitions", "Money", "Work/"] {
        let outside_code = copy.text.replace("`[[Code/Stays]]`", "");
        assert!(!outside_code.contains(leak), "{leak} left in the copy");
    }
    assert_eq!(copy.title, "Plan");
    assert_eq!(copy.files["Fp"].name, "photo.png");
    assert_eq!(copy.files["Fp"].mime, "image/png");
    assert_eq!(copy.files["Fp"].size, 5);
    assert_eq!(copy.files["Fb"].of, "b");
    assert_eq!(copy.file_for("Fp.png"), Some("Fp"));
    assert_eq!(copy.file_for("Fq"), Some("Fq"));
    assert_eq!(copy.file_for("photo.png"), None);
    assert_eq!(copy.files_by_attachment()["q"], "Fq");
    // Without a file's id there is no copy yet.
    let mut partial = ids(&plan);
    partial.remove("b");
    assert!(plan.finish(&partial, 5).is_none());
}

#[test]
fn reference_definitions_lose_their_private_destinations() {
    let text = "[Details][private] and ![pic][p]\n\n\
        [private]: ../Confidential/Acquisition.md \"Title\"\n\
        [p]: <attachments/photo.png>\n\
        [web]: https://example.com\n\
        [^1]: A footnote: Confidential/x.md\n";
    let r = vault(&[
        ("n", "Work/Plan.md", N, text),
        ("p", "Work/attachments/photo.png", A, "12345"),
        ("t", "Confidential/Acquisition.md", N, "secret"),
    ]);
    let plan = plan(&r, "n").unwrap();
    let copy = plan.finish(&ids(&plan), 0).unwrap();
    assert_eq!(
        copy.text,
        "[Details][private] and ![pic][p]\n\n\
        [private]: <> \"Title\"\n\
        [p]: Fp.png\n\
        [web]: https://example.com\n\
        [^1]: A footnote: Confidential/x.md\n"
    );
}

#[test]
fn addresses_across_lines_in_quotes_and_lists_are_rewritten_too() {
    let text = "[details][d] [quoted][q] [listed][l]\n\n\
        [d]:\n  ../Private/Acquisition.md\n\n\
        > [q]: ../Private/Acquisition.md\n\n\
        - [l]: <../Private/Acquisition.md>\n\n\
        <a\nhref=\"../Private/Acquisition.md\">x</a> <img class=x\n  src='photo.png'>\n\n\
        - one\n    - [[Private/Acquisition]] nested\n";
    let r = vault(&[
        ("n", "Plan.md", N, text),
        ("p", "photo.png", A, "12345"),
        ("t", "Private/Acquisition.md", N, "secret"),
    ]);
    let plan = plan(&r, "n").unwrap();
    let copy = plan.finish(&ids(&plan), 0).unwrap();
    assert!(!copy.text.contains("Private"), "{}", copy.text);
    assert!(copy.text.contains("[d]:\n  <>"), "{}", copy.text);
    assert!(copy.text.contains("<a\nhref=\"\">x</a>"), "{}", copy.text);
    assert!(copy.text.contains("src='Fp.png'"), "{}", copy.text);
    assert!(
        copy.text.contains("    - Acquisition nested"),
        "{}",
        copy.text
    );
}

#[test]
fn destinations_with_parentheses_leave_nothing_behind() {
    let text = "[benefits](../Archive/(old)/Secret/Payroll.md) and [x](Archive/\\(old/Secret/Payroll.md)\n";
    let r = vault(&[
        ("n", "Work/Plan.md", N, text),
        ("t", "Archive/(old)/Secret/Payroll.md", N, "secret"),
    ]);
    let copy = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
    assert_eq!(copy.text, "benefits and x\n");
}

#[test]
fn links_inside_a_links_label_are_rewritten_with_it() {
    let text = "[<img src=\"photo.png\">](Other.md) [![](photo.png)](Other.md) \
        [see <a href=\"Other.md\">x</a>](report.pdf)";
    let r = vault(&[
        ("n", "Plan.md", N, text),
        ("p", "photo.png", A, "12345"),
        ("q", "report.pdf", A, "1"),
        ("o", "Other.md", N, "other"),
    ]);
    let plan = plan(&r, "n").unwrap();
    // (It used to panic here.)
    let copy = plan.finish(&ids(&plan), 0).unwrap();
    assert!(
        copy.text.starts_with("<img src=\"Fp.png\"> "),
        "{}",
        copy.text
    );
    assert!(
        copy.text.ends_with("[see <a href=\"\">x</a>](Fq.pdf)"),
        "{}",
        copy.text
    );
    assert!(!copy.text.contains("Other.md"), "{}", copy.text);
}

#[test]
fn a_note_once_shared_with_an_outside_editor_carries_no_files() {
    let text = "![[photo.png]] [[Payroll.csv|pay]] <img src=\"photo.png\">\n\n[p]: photo.png\n";
    let mut r = vault(&[
        ("n", "Plan.md", N, text),
        ("p", "photo.png", A, "12345"),
        ("s", "Payroll.csv", A, "1"),
    ]);
    let with_files = plan(&r, "n").unwrap();
    assert_eq!(with_files.files().len(), 2);
    // Someone outside the vault could once edit it.
    r.authors = Some(crate::memberlog::Authors::for_tests(
        "v",
        &[("n", "mallory")],
    ));
    let plan = plan(&r, "n").unwrap();
    assert!(plan.files().is_empty());
    let copy = plan.finish(&BTreeMap::new(), 0).unwrap();
    assert_eq!(copy.text, "photo.png pay <img src=\"\">\n\n[p]: <>\n");
    // Another note of the vault, never shared so, still does.
    r.authors = Some(crate::memberlog::Authors::for_tests(
        "v",
        &[("other", "mallory")],
    ));
    assert_eq!(super::plan(&r, "n").unwrap().files().len(), 2);
    // Without a verified log, no files either.
    r.authors = None;
    assert!(super::plan(&r, "n").unwrap().files().is_empty());
}

#[test]
fn names_shown_instead_of_links_are_text() {
    let r = vault(&[(
        "n",
        "Plan.md",
        N,
        "[[A*b*_c_]] [[x|*bold* <b>x</b> @2026-01-01]]",
    )]);
    let copy = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
    assert_eq!(
        copy.text,
        "A\\*b\\*\\_c\\_ \\*bold\\* \\<b\\>x\\</b\\> \\@2026-01-01"
    );
}

#[test]
fn a_note_in_the_trash_is_gone_and_only_notes_have_copies() {
    let r = vault(&[
        ("n", "Plan.md", N, "secret text"),
        ("d", "Sketch.drawing", D, ""),
    ]);
    r.index.set_icon("n", Some("🌱"));
    let live = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
    assert_eq!(live.icon.as_deref(), Some("🌱"));
    r.index.trash("n", 2);
    let gone = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
    assert!(gone.gone);
    assert!(gone.text.is_empty() && gone.files.is_empty());
    assert!(!gone.same_as(&live));
    assert!(plan(&r, "d").is_none());
    assert!(plan(&r, "missing").is_none());
}

#[test]
fn same_as_ignores_when_it_was_put_up() {
    let a = sample();
    let mut b = sample();
    b.published_at = 99;
    assert!(a.same_as(&b));
    b.text.push('!');
    assert!(!a.same_as(&b));
}

#[test]
fn tag_addresses_finds_src_and_href_only() {
    let tag = r#"<img alt='a "b"' SRC="x.png" data-src=y href=z.pdf>"#;
    let got: Vec<(&str, bool)> = tag_addresses(tag)
        .into_iter()
        .map(|(a, b, s)| (&tag[a..b], s))
        .collect();
    assert_eq!(got, [("x.png", true), ("z.pdf", false)]);
    assert!(tag_addresses("<a href>").is_empty());
    assert!(tag_addresses("< not a tag").is_empty());
}
