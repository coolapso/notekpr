use super::*;

#[test]
fn revisions_change_with_every_change_deletions_too() {
    let n = NoteDoc::new();
    let r0 = n.revision();
    n.set_text("abc");
    let r1 = n.revision();
    assert_ne!(r0, r1);
    n.set_text("ab");
    assert_ne!(n.revision(), r1, "a deletion is a change");
    let r2 = n.revision();
    n.set_text("ab");
    assert_eq!(n.revision(), r2, "nothing changed");
    // Received changes count too; two documents never share one.
    let m = NoteDoc::from_updates([n.encode_state().as_slice()]).unwrap();
    assert_ne!(m.revision(), n.revision());
    let rm = m.revision();
    m.apply_update(&n.set_text("abd").unwrap()).unwrap();
    assert_ne!(m.revision(), rm);

    let i = IndexDoc::new();
    i.create("a", "A.md", EntryKind::Note, 1);
    let r = i.revision();
    i.trash("a", 2);
    assert_ne!(i.revision(), r);
    let r = i.revision();
    i.remove("a");
    assert_ne!(i.revision(), r);
}

#[test]
fn crafted_updates_found_by_fuzzing_do_not_panic() {
    // Divided by zero in yrs's block lookup while committing (patched in
    // vendor/yrs).
    let crash: &[u8] = &[
        1, 6, 0, 0, 50, 1, 0, 0, 0, 0, 0, 0, 4, 0, 24, 0, 0, 0, 0, 0, 0, 0, 0, 0, 253,
    ];
    let _ = NoteDoc::new().apply_update(crash);
    let _ = IndexDoc::new().apply_update(crash);
    // Spliced a second run of blocks into one client's list; panicked
    // while encoding the commit (refused while decoding now).
    let crash: &[u8] = &[
        3, 3, 3, 45, 0, 1, 1, 1, 1, 1, 1, 1, 0, 3, 0, 23, 3, 1, 255, 255, 255, 255, 255, 255, 255,
        147, 3, 3, 1, 3, 3, 1, 1, 1, 1, 1, 1, 1, 0, 3, 0, 0, 2, 0, 23, 3, 129, 3, 3, 1, 3, 3, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 17, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let _ = NoteDoc::new().apply_update(crash);
    let _ = IndexDoc::new().apply_update(crash);
    // A map value declaring a huge entry count made yrs reserve ~2 GB.
    let bomb: &[u8] = &[
        1, 247, 95, 44, 90, 72, 25, 9, 165, 255, 44, 118, 255, 255, 255, 255, 5, 255, 255, 255,
        147, 25, 9, 165, 254, 255,
    ];
    let t = std::time::Instant::now();
    let _ = NoteDoc::new().apply_update(bomb);
    assert!(t.elapsed() < std::time::Duration::from_millis(50));
    // Unwrapped a failed lookup when filling a gap (patched in vendor/yrs).
    let crash: &[u8] = &[
        3, 3, 3, 4, 0, 0, 0, 0, 0, 0, 0, 44, 187, 187, 187, 187, 187, 187, 187, 187, 187, 3, 3, 3,
        1, 0, 24, 0, 0, 0, 0, 0, 0,
    ];
    let _ = NoteDoc::new().apply_update(crash);
    let _ = IndexDoc::new().apply_update(crash);
    // Unwrapped a missing map entry while squashing blocks on commit
    // (patched in vendor/yrs). It deletes a map one of whose keys still
    // has live values: collecting the map freed memory those values
    // pointed at, and the commit then wrote into it (patched in
    // vendor/yrs too). Memory errors fail only under AddressSanitizer,
    // or now and then on macOS.
    let crash: &[u8] = &[
        3, 3, 1, 1, 7, 1, 1, 122, 1, 1, 83, 1, 1, 1, 1, 41, 1, 1, 39, 1, 152, 1, 203, 1, 65, 1, 3,
        1, 1, 0, 0, 52, 20, 1, 1, 0, 91, 59, 1, 73, 0, 2, 2, 2, 2, 3, 3, 3, 50, 1, 0, 4, 0, 0, 0,
        3, 3, 1, 0, 0, 0, 0, 3, 0, 23, 3, 1, 3, 17, 5, 126, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
        5, 5, 5, 5, 5, 5, 69, 5, 5, 36, 2, 3, 49, 1, 16, 0, 0, 1, 16, 0, 0, 0, 3, 1, 1, 1, 1, 3, 1,
        1, 1, 0, 0, 3, 3, 1, 0, 0, 1, 1, 1, 1, 0, 0, 7, 1, 1, 3, 15, 1, 1, 1, 0, 0, 0, 0, 0, 0, 23,
        3, 3, 1, 1, 0, 0, 0, 1, 0, 3, 71, 16, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 3, 1, 1,
        3, 3, 1, 1, 1, 1, 1, 0, 0, 7, 1, 1, 3, 15, 1, 1, 0, 3, 23, 3, 3, 0, 0, 1, 1, 3, 5, 40, 1,
        17, 126, 5, 5, 5, 5, 5, 5, 5, 1, 1, 0, 16, 2, 1, 1, 0, 4, 1, 6, 0, 51, 0, 6, 0, 0, 0, 0, 2,
        2, 2, 0, 128, 0, 0, 0, 0,
    ];
    let _ = NoteDoc::new().apply_update(crash);
    let _ = IndexDoc::new().apply_update(crash);
}

#[test]
fn subdocuments_are_refused() {
    // From y-crdt issue #806: the first adds a subdocument, the second
    // deletes it, and yrs's commit read memory its garbage collection
    // had just freed. notekpr never makes subdocuments: refused (patched
    // in vendor/yrs).
    let add: &[u8] = &[
        1, 3, 3, 0, 7, 1, 0, 1, 7, 0, 3, 0, 1, 9, 4, 3, 1, 0, 116, 0, 0,
    ];
    let delete: &[u8] = &[0, 1, 3, 1, 0, 32];
    let note = NoteDoc::new();
    assert!(note.apply_update(add).is_err());
    let _ = note.apply_update(delete);
    let index = IndexDoc::new();
    assert!(index.apply_update(add).is_err());
    let _ = index.apply_update(delete);
}

#[test]
fn a_block_stays_out_of_a_list_it_does_not_belong_to() {
    // From y-crdt issue #806: blocks repeating clocks the note already
    // has, but under another parent, were linked into the note's text
    // and recorded under that parent's key; the commit then merged them
    // away, and the next update read the key's freed block (patched in
    // vendor/yrs). Memory errors fail only under AddressSanitizer.
    let theirs = Doc::with_client_id(1);
    let text = theirs.get_or_insert_text(NOTE_TEXT);
    text.insert(&mut theirs.transact_mut(), 0, "hello world");
    text.remove_range(&mut theirs.transact_mut(), 2, 3);
    let note = NoteDoc::new();
    note.apply_update(
        &theirs
            .transact()
            .encode_state_as_update_v1(&StateVector::default()),
    )
    .unwrap();
    // Client 1 from clock 0: 638 deleted elements under root "a", key "}".
    let crafted: [&[u8]; 2] = [
        &[1, 1, 1, 0, 49, 1, 1, 97, 1, 125, 254, 4, 0],
        &[1, 1, 0, 5, 49, 1, 1, 97, 1, 125, 4, 0],
    ];
    for update in crafted {
        let _ = note.apply_update(update);
    }
    assert_eq!(note.text(), "he world");
}

#[test]
fn an_update_cannot_use_up_someone_elses_clock() {
    // Found by review: an editor could send blocks under another app's
    // client id (it is in every update that app sends) ending at
    // u32::MAX, so that app's next edit overflowed its clock (patched
    // in vendor/yrs: Update::decode takes clocks below 2^31 only).
    fn var(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    let n = NoteDoc::new();
    let mine = n.set_text("a").unwrap();
    // The update's one client: [clients, blocks, client id, …].
    let (mut client, mut shift) = (0u64, 0);
    for &b in &mine[2..] {
        client |= u64::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            break;
        }
    }
    let mut crafted = vec![1, 2];
    var(client, &mut crafted);
    var(1, &mut crafted); // after "a", the client's clock 0
    crafted.push(10); // a skip …
    var(u64::from(u32::MAX - 2), &mut crafted);
    crafted.push(0x84); // … then "z" after "a", ending at u32::MAX
    var(client, &mut crafted);
    var(0, &mut crafted);
    crafted.extend([1, b'z', 0]); // and no deletions
    assert!(n.apply_update(&crafted).is_err());
    n.set_text("ab").unwrap();
    assert_eq!(n.text(), "ab");
}

#[test]
fn a_failed_retry_keeps_others_waiting_changes() {
    // Found by review: when what pending changes waited for arrived,
    // yrs took them out to retry them, and a failing one dropped them
    // all: here bob's "hello", waiting for alice's "a", would be gone
    // from the note's state (and from any snapshot of it) (patched in
    // vendor/yrs: TransactionMut::keep_pending).
    let (alice, bob, carol) = (10, 20, 30); // carol is retried first
    let one = |client: u8, block: &[u8]| [&[1, 1, client, 0][..], block, &[0]].concat();
    // alice: "a" in the note's text.
    let a = one(alice, b"\x04\x01\x07content\x01a");
    // bob: "hello" after alice's "a".
    let hello = one(bob, &[0x84, alice, 0, 5, b'h', b'e', b'l', b'l', b'o']);
    // carol: text whose parent is alice's "a", which isn't a type.
    let bad = one(carol, &[0x04, 0x00, alice, 0, 1, b'p']);
    let n = NoteDoc::new();
    n.apply_update(&hello).unwrap();
    n.apply_update(&bad).unwrap();
    let _ = n.apply_update(&a);
    let state = n.encode_state();
    assert!(state.windows(5).any(|w| w == b"hello"));
}

#[test]
fn a_block_from_clock_2_31_on_is_refused() {
    // Found by fuzzing: a block at clock 2^31 or more, past a gap. yrs
    // subtracted clocks as i32, so it saw no gap and had nowhere to put
    // the block; dropped there, it was freed while the note still pointed
    // at it, and reading the note looped forever or crashed (patched in
    // vendor/yrs: Update::integrate, BlockStore::fits; such clocks are
    // refused while decoding now, see MAX_CLOCK). Run on a thread: the
    // old code never returns.
    let update: &'static [u8] = &[
        1, 9, 1, 0, 1, 0, 1, 0, 0, 33, 1, 1, 1, 1, 1, 255, 115, 196, 1, 65, 1, 65, 1, 115, 196, 1,
        38, 1, 65, 1, 3, 1, 1, 0, 0, 0, 61, 10, 170, 170, 170, 170, 170, 170, 170, 1, 167, 1, 0, 1,
        119, 1, 53, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 3, 1, 1, 91, 1,
    ];
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let n = NoteDoc::new();
        assert!(n.apply_update(update).is_err());
        let _ = n.text();
        let i = IndexDoc::new();
        assert!(i.apply_update(update).is_err());
        let _ = i.resolved_paths();
        done.send(()).unwrap();
    });
    ended
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("applying the update ended");
}

#[test]
fn an_update_claiming_a_billion_clients_is_refused_at_once() {
    // Found by fuzzing: this made yrs reserve ~2 GB before failing.
    let bomb: &[u8] = &[0x83, 0x83, 0x83, 0xff, 0x83, 0x2d, 0xff];
    let t = std::time::Instant::now();
    assert!(NoteDoc::new().apply_update(bomb).is_err());
    assert!(IndexDoc::new().apply_update(bomb).is_err());
    assert!(t.elapsed() < std::time::Duration::from_millis(50));
    // Real updates still apply.
    let n = NoteDoc::new();
    let u = n.set_text("hello").unwrap();
    let m = NoteDoc::new();
    m.apply_update(&u).unwrap();
    assert_eq!(m.text(), "hello");
    let empty = NoteDoc::new().encode_state();
    NoteDoc::new().apply_update(&empty).unwrap();
}

#[test]
fn note_concurrent_edits_merge() {
    let a = NoteDoc::new();
    let u0 = a.set_text("Hello world").unwrap();
    let b = NoteDoc::from_updates([u0.as_slice()]).unwrap();
    let ua = a.set_text("Hello brave world").unwrap();
    let ub = b.set_text("Hello world!").unwrap();
    a.apply_update(&ub).unwrap();
    b.apply_update(&ua).unwrap();
    assert_eq!(a.text(), "Hello brave world!");
    assert_eq!(a.text(), b.text());
    // Replaying is harmless.
    a.apply_update(&ua).unwrap();
    a.apply_update(&u0).unwrap();
    assert_eq!(a.text(), "Hello brave world!");
    // Snapshot reproduces state.
    let c = NoteDoc::from_updates([a.encode_state().as_slice()]).unwrap();
    assert_eq!(c.text(), a.text());
}

#[test]
fn remote_updates_are_not_reported_as_local() {
    let a = NoteDoc::new();
    let u = a.set_text("x").unwrap();
    let b = NoteDoc::new();
    b.apply_update(&u).unwrap();
    assert!(b.take_local_update().is_none());
}

#[test]
fn undo_redo() {
    let mut a = NoteDoc::new();
    a.enable_undo();
    a.set_text("one");
    a.undo_boundary();
    a.set_text("one two");
    assert!(a.undo().is_some());
    assert_eq!(a.text(), "one");
    assert!(a.redo().is_some());
    assert_eq!(a.text(), "one two");
}

#[test]
fn encoded_state_never_contains_deleted_text() {
    let contains = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    let mut a = NoteDoc::new();
    a.enable_undo();
    a.set_text("hello SECRETPASSWORD world");
    a.undo_boundary();
    a.set_text("hello world");
    let state = a.encode_state();
    assert!(!contains(&state, b"SECRETPASSWORD"));
    // The state is still complete: it rebuilds the text and merges with
    // replicas that saw the deletion.
    let b = NoteDoc::from_updates([state.as_slice()]).unwrap();
    assert_eq!(b.text(), "hello world");
    let c = NoteDoc::new();
    c.apply_update(&a.encode_state()).unwrap();
    c.set_text("hello world!");
    a.apply_update(&c.encode_state()).unwrap();
    assert_eq!(a.text(), "hello world!");
    // Undo still restores the deleted text locally.
    assert!(a.undo().is_some());
}

#[test]
fn entry_icons() {
    let a = IndexDoc::new();
    let u = a.create("n", "Trip.md", EntryKind::Note, 5).unwrap();
    let b = IndexDoc::from_updates([u.as_slice()]).unwrap();
    assert_eq!(a.get("n").unwrap().icon, None);
    let u = a.set_icon("n", Some("🏖️")).unwrap();
    b.apply_update(&u).unwrap();
    let e = b.get("n").unwrap();
    assert_eq!((e.icon.as_deref(), e.modified), (Some("🏖️"), 5));
    let u = b.set_icon("n", None).unwrap();
    a.apply_update(&u).unwrap();
    assert_eq!(a.get("n").unwrap().icon, None);
    // One written by another client without the rules isn't shown.
    let u = a
        .set_icon("n", Some(&"x".repeat(MAX_ICON_CHARS + 1)))
        .unwrap();
    b.apply_update(&u).unwrap();
    assert_eq!(b.get("n").unwrap().icon, None);
    assert_eq!(clean_icon(" 📁\n").unwrap().as_deref(), Some("📁"));
    assert_eq!(clean_icon("  ").unwrap(), None);
    assert!(clean_icon(&"x".repeat(MAX_ICON_CHARS + 1)).is_err());
}

fn picture(byte: u8) -> Picture {
    Picture::new("image/webp", vec![byte; 300], Picture::ENTRY).unwrap()
}

/// What an app from before pictures reads of an entry's icon.
fn old_apps_icon(d: &IndexDoc, id: &str) -> Option<String> {
    let txn = d.doc.transact();
    match d.files.get(&txn, id)? {
        Out::YMap(m) => any_str(m.get(&txn, "icon")),
        _ => None,
    }
}

#[test]
fn entry_pictures() {
    let a = IndexDoc::new();
    let u = a.create("n", "Trip.md", EntryKind::Note, 5).unwrap();
    let b = IndexDoc::from_updates([u.as_slice()]).unwrap();
    a.set_icon("n", Some("🏖️"));
    // A picture takes the icon's place, and syncs like it.
    let u = a.set_picture("n", &picture(1)).unwrap();
    b.apply_update(&a.encode_state()).unwrap();
    let e = b.get("n").unwrap();
    assert_eq!((e.icon, e.picture, e.modified), (None, Some(picture(1)), 5));
    assert_eq!(old_apps_icon(&b, "n"), None, "older apps show none");
    // The same picture again is no change, nor is one too large.
    assert_eq!(a.set_picture("n", &picture(1)), None);
    assert!(!u.is_empty());
    let big = Picture {
        mime: "image/png".into(),
        data: vec![1; Picture::ENTRY.bytes + 1],
    };
    assert_eq!(a.set_picture("n", &big), None);
    assert_eq!(a.get("n").unwrap().picture, Some(picture(1)));
    // An icon replaces it — also one set by an older app — and so does
    // removing the icon.
    let u = b.set_icon("n", Some("🌱")).unwrap();
    a.apply_update(&u).unwrap();
    let e = a.get("n").unwrap();
    assert_eq!((e.icon.as_deref(), e.picture), (Some("🌱"), None));
    a.set_picture("n", &picture(2));
    let u = a.set_icon("n", None).unwrap();
    b.apply_update(&a.encode_state()).unwrap();
    assert!(!u.is_empty());
    let e = b.get("n").unwrap();
    assert_eq!((e.icon, e.picture), (None, None));

    // Set at once on two devices: both end up with the same one.
    a.set_icon("n", Some("🧭"));
    b.set_picture("n", &picture(3));
    let (sa, sb) = (a.encode_state(), b.encode_state());
    a.apply_update(&sb).unwrap();
    b.apply_update(&sa).unwrap();
    let (ea, eb) = (a.get("n").unwrap(), b.get("n").unwrap());
    assert_eq!((&ea.icon, &ea.picture), (&eb.icon, &eb.picture));
    assert!(
        ea.icon.is_some() != ea.picture.is_some(),
        "one or the other"
    );

    // Snapshots keep them.
    let c = IndexDoc::from_updates([a.encode_state().as_slice()]).unwrap();
    assert_eq!(c.get("n").unwrap().picture, ea.picture);
}

#[test]
fn only_valid_pictures_show() {
    let a = IndexDoc::new();
    a.create("n", "Trip.md", EntryKind::Note, 5);
    let set = |v: Any| {
        a.mutate(|txn| {
            let m = a.entry_map(txn, "n").unwrap();
            m.try_update(txn, "icon", v);
        });
        a.get("n").unwrap()
    };
    let map = |mime: &str, data: Any| {
        Any::Map(Arc::new(HashMap::from([
            ("mime".to_string(), Any::from(mime)),
            ("data".to_string(), data),
        ])))
    };
    let bytes = |n: usize| Any::Buffer(Arc::from(vec![1u8; n].as_slice()));
    let ok = set(map("image/png", bytes(Picture::ENTRY.bytes)));
    assert_eq!(ok.picture.map(|p| p.data.len()), Some(Picture::ENTRY.bytes));
    for bad in [
        map("image/png", bytes(Picture::ENTRY.bytes + 1)),
        map("image/svg+xml", bytes(10)),
        map("image/png", bytes(0)),
        map("image/png", Any::from("AQID")),
        Any::from(12.0),
    ] {
        let e = set(bad);
        assert_eq!((e.icon, e.picture), (None, None));
    }
}

#[test]
fn pictures_are_told_apart_and_by_their_type() {
    assert_eq!(picture(1).id(), picture(1).id());
    assert_ne!(picture(1).id(), picture(2).id());
    let mut png = picture(1);
    png.mime = "image/png".into();
    assert_ne!(png.id(), picture(1).id());
    assert_eq!(png.id().len(), 16);
    assert!(png.data_url().starts_with("data:image/png;base64,AQEB"));
}

#[test]
fn entry_order() {
    let a = IndexDoc::new();
    a.create("f", "Trips", EntryKind::Folder, 1);
    a.create("n", "Trips/Rome.md", EntryKind::Note, 1);
    a.create("m", "Trips/Oslo.md", EntryKind::Note, 1);
    let b = IndexDoc::from_updates([a.encode_state().as_slice()]).unwrap();
    let u = a
        .set_order([("n", Some("V")), ("m", Some("k")), ("f", Some("G"))])
        .unwrap();
    b.apply_update(&u).unwrap();
    let e = b.get("n").unwrap();
    assert_eq!((e.order.as_deref(), e.modified), (Some("V"), 1));
    // A rename within the folder keeps it, a move elsewhere drops it.
    b.rename("n", "Trips/Roma.md", 2);
    assert_eq!(b.get("n").unwrap().order.as_deref(), Some("V"));
    b.rename("n", "Roma.md", 3);
    assert_eq!(b.get("n").unwrap().order, None);
    // Moving a folder: its own key goes, those of its contents stay.
    b.rename_folder("Trips", "Archive/Trips", 4);
    assert_eq!(b.get("f").unwrap().order, None);
    assert_eq!(b.get("m").unwrap().order.as_deref(), Some("k"));
    // Removing it; invalid keys are neither written nor shown.
    b.set_order([("m", None), ("f", Some("a0"))]);
    assert_eq!(
        (b.get("m").unwrap().order, b.get("f").unwrap().order),
        (None, None)
    );
    {
        let mut txn = a.doc.transact_mut();
        let m = a.entry_map(&txn, "m").unwrap();
        m.insert(&mut txn, "order", "not a key");
    }
    assert_eq!(a.get("m").unwrap().order, None);
}

#[test]
fn index_ops_merge() {
    let a = IndexDoc::new();
    let u = a.create("n1", "Inbox/Idea.md", EntryKind::Note, 1).unwrap();
    let b = IndexDoc::from_updates([u.as_slice()]).unwrap();
    // Concurrent rename on A and trash on B both apply.
    let ra = a.rename("n1", "Projects/Idea.md", 2).unwrap();
    let tb = b.trash("n1", 3).unwrap();
    a.apply_update(&tb).unwrap();
    b.apply_update(&ra).unwrap();
    for d in [&a, &b] {
        let e = d.get("n1").unwrap();
        assert_eq!(e.path, "Projects/Idea.md");
        assert_eq!(e.trashed, Some(3));
    }
    let r = a.restore("n1").unwrap();
    b.apply_update(&r).unwrap();
    assert!(b.get("n1").unwrap().is_live());
    assert_eq!(b.folders(), vec!["Projects".to_string()]);
}

#[test]
fn deleted_for_good_leaves_the_trash_until_undone() {
    let a = IndexDoc::new();
    a.create("n", "Old.md", EntryKind::Note, 1);
    a.create("m", "Other.md", EntryKind::Note, 1);
    a.trash("n", 2);
    let u = a.mark_purged(["n", "m"], 3).unwrap();
    let b = IndexDoc::from_updates([a.encode_state().as_slice(), u.as_slice()]).unwrap();
    for d in [&a, &b] {
        let e = d.get("n").unwrap();
        assert_eq!((e.trashed, e.purged), (Some(2), Some(3)));
        assert!(!e.is_live() && !e.in_trash());
        // Deleted for good straight away (never trashed): trashed too.
        let m = d.get("m").unwrap();
        assert_eq!((m.trashed, m.purged), (Some(3), Some(3)));
    }
    // Can't come out of the trash while deleted for good.
    assert!(a.restore("n").is_none());
    assert!(!a.get("n").unwrap().is_live());
    assert!(a.find_by_path("Old.md").is_none());
    // Undone: back in the trash, from where it can be restored.
    b.apply_update(&a.unmark_purged("n").unwrap()).unwrap();
    let e = b.get("n").unwrap();
    assert!(e.in_trash() && e.purged.is_none());
    b.restore("n").unwrap();
    assert!(b.get("n").unwrap().is_live());
}

#[test]
fn duplicate_paths_resolve_deterministically() {
    let a = IndexDoc::new();
    let b = IndexDoc::new();
    let ua = a.create("x", "Note.md", EntryKind::Note, 10).unwrap();
    let ub = b.create("y", "Note.md", EntryKind::Note, 20).unwrap();
    a.apply_update(&ub).unwrap();
    b.apply_update(&ua).unwrap();
    let ra = a.resolved_paths();
    let rb = b.resolved_paths();
    assert_eq!(ra.get("Note.md").unwrap().id, "x");
    assert_eq!(ra.get("Note 2.md").unwrap().id, "y");
    assert_eq!(ra.keys().collect::<Vec<_>>(), rb.keys().collect::<Vec<_>>());
}

#[test]
fn kinds_from_newer_releases_stay_hidden_but_go_with_their_folder() {
    let a = IndexDoc::new();
    a.create("f", "A", EntryKind::Folder, 1);
    a.create("n", "A/c.md", EntryKind::Note, 1);
    a.create_unknown_kind("b", "A/plan");
    a.create_unknown_kind("solo", "Only/board");
    assert_eq!(
        a.entries()
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        ["f", "n"]
    );
    assert!(a.get("b").is_none());
    assert!(a.holds_unknown("A") && !a.holds_unknown("B"));
    // A folder holding only such an entry is still a folder.
    assert!(a.folders().contains(&"Only".to_string()));

    let raw = |id: &str| {
        a.all_paths()
            .into_iter()
            .find(|(i, _, _)| i == id)
            .map(|(_, p, live)| (p, live))
            .unwrap()
    };
    a.rename_folder("A", "Z", 2).unwrap();
    assert_eq!(raw("b"), ("Z/plan".to_string(), true));
    assert_eq!(a.get("n").unwrap().path, "Z/c.md");
    a.trash_folder("Z", 3).unwrap();
    assert_eq!(raw("b"), ("Z/plan".to_string(), false));
    assert!(a.get("n").unwrap().in_trash());
    assert!(!a.holds_unknown("Z"));
}

#[test]
fn folder_rename() {
    let a = IndexDoc::new();
    a.create("f", "A", EntryKind::Folder, 1);
    a.create("n", "A/B/c.md", EntryKind::Note, 1);
    a.create("m", "AB/d.md", EntryKind::Note, 1);
    a.rename_folder("A", "Z", 2).unwrap();
    assert_eq!(a.get("f").unwrap().path, "Z");
    assert_eq!(a.get("n").unwrap().path, "Z/B/c.md");
    assert_eq!(a.get("m").unwrap().path, "AB/d.md");
}
