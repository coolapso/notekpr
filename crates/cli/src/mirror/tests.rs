//! Unit tests of how the mirror merges an edited file.

use super::*;

#[test]
fn base_selection_prefers_what_the_editor_loaded() {
    let v1 = "line one\nline two\n".to_string();
    let v2 = "line one\nline two\nremote addition\n".to_string();
    // The editor loaded v1 and appended a line; v1 is the closest base.
    let disk = "line one\nline two\nlocal addition\n";
    assert_eq!(choose_base(&[v1.clone(), v2.clone()], disk), Some(0));
    // The editor reloaded v2 and edited it.
    let disk = "line one\nline two\nremote addition\nmore\n";
    assert_eq!(choose_base(&[v1.clone(), v2.clone()], disk), Some(1));
    // A remote edit of another line.
    let v3 = "line ONE\nline two\n".to_string();
    assert_eq!(
        choose_base(&[v1.clone(), v3.clone()], "line one\nline 2\n"),
        Some(0)
    );
    assert_eq!(
        choose_base(&[v1.clone(), v3.clone()], "line ONE\nline 2\n"),
        Some(1)
    );
    // Ties go to the newest.
    assert_eq!(choose_base(&[v1.clone(), v1.clone()], "x"), Some(1));
    assert_eq!(choose_base(&[], "x"), None);
}

#[test]
fn versions_before_the_last_save_are_not_starting_points() {
    let b = |h: &str, read| Base {
        state: vec![],
        hash: h.into(),
        read,
    };
    let hashes = |bs: &[Base]| bs.iter().map(|b| b.hash.clone()).collect::<Vec<_>>();
    // Only our writes: the editor may hold any of them.
    assert_eq!(
        hashes(candidate_bases(&[b("w1", false), b("w2", false)])),
        ["w1", "w2"]
    );
    // It saved r2: w1 is history (a file equal to it is a revert), w3 may
    // have been reloaded.
    let bases = [b("w1", false), b("r2", true), b("w3", false)];
    assert_eq!(hashes(candidate_bases(&bases)), ["r2", "w3"]);
    // The same text read and written keeps the "read" mark.
    let mut rec = FileRecord {
        path: "a.md".into(),
        disk: None,
        kind: EntryKind::Note,
        hash: String::new(),
        size: 0,
        mtime_ns: 0,
        checked_ns: 0,
        bases: vec![],
    };
    push_base(&mut rec, vec![], "h", true);
    push_base(&mut rec, vec![], "h", false);
    assert_eq!(rec.bases.len(), 1);
    assert!(rec.bases[0].read);
}

#[test]
fn stale_editor_save_preserves_remote_edit() {
    // Live document, then a remote edit lands after the file was written.
    let base_doc = NoteDoc::new();
    base_doc.set_text("alpha\nbeta\n");
    let base_state = base_doc.encode_state();
    let live = NoteDoc::from_updates([base_state.as_slice()]).unwrap();
    let remote = NoteDoc::from_updates([base_state.as_slice()]).unwrap();
    let u = remote.set_text("alpha\nbeta\ngamma (remote)\n").unwrap();
    live.apply_update(&u).unwrap();
    // The editor saves its stale buffer with a local change.
    let disk = "alpha (local)\nbeta\n";
    let bases = vec![base_doc.text(), live.text()];
    let i = choose_base(&bases, disk).unwrap();
    assert_eq!(i, 0);
    let fork = fork_note(&base_state).unwrap();
    let up = fork
        .apply_edits(&textdiff::diff(&fork.text(), disk))
        .unwrap();
    live.apply_update(&up).unwrap();
    assert_eq!(live.text(), "alpha (local)\nbeta\ngamma (remote)\n");
}
