use serde_json::json;

use super::*;
use crate::doc::EntryKind;

fn item(id: &str, created: f64, shape: &str) -> LibraryItem {
    let raw = json!([{"id": format!("{id}-el"), "type": shape, "width": 10, "height": 10}]);
    LibraryItem {
        id: id.into(),
        status: "unpublished".into(),
        created,
        name: Some(format!("{shape} {id}")),
        elements: notekpr_draw::restore::restore_elements(
            raw.as_array().unwrap(),
            &mut Ids::new(1),
        ),
    }
}

fn ids(index: &IndexDoc) -> Vec<String> {
    items(index).into_iter().map(|i| i.id).collect()
}

#[test]
fn concurrent_adds_on_two_devices_both_stay() {
    let a = IndexDoc::new();
    let u = a
        .create("d", "Board.drawing", EntryKind::Drawing, 1)
        .unwrap();
    let b = IndexDoc::from_updates([u.as_slice()]).unwrap();
    let ua = add(&a, &item("one", 1.0, "rectangle"), 1 << 20)
        .unwrap()
        .unwrap();
    let ub = add(&b, &item("two", 2.0, "ellipse"), 1 << 20)
        .unwrap()
        .unwrap();
    a.apply_update(&ub).unwrap();
    b.apply_update(&ua).unwrap();
    for d in [&a, &b] {
        assert_eq!(ids(d), ["two", "one"], "newest first");
        // The file tree doesn't see it.
        assert_eq!(d.entries().len(), 1);
        assert_eq!(d.resolved_paths().len(), 1);
    }
    let two = &items(&a)[0];
    assert_eq!(two, &item("two", 2.0, "ellipse"));

    // Removing one, on one device, removes it on the other.
    let r = remove(&b, ["one"]).unwrap();
    a.apply_update(&r).unwrap();
    assert_eq!(ids(&a), ["two"]);
    assert!(remove(&a, ["one"]).is_none(), "nothing left to remove");

    // A snapshot (and anything built from one) keeps it.
    let c = IndexDoc::from_updates([a.encode_state().as_slice()]).unwrap();
    assert_eq!(ids(&c), ["two"]);
}

#[test]
fn an_item_larger_than_an_update_may_carry_is_refused() {
    let index = IndexDoc::new();
    let mut big = item("big", 1.0, "text");
    big.elements[0].set("text", json!("x".repeat(5000)));
    let err = add(&index, &big, 4096).unwrap_err();
    assert!(matches!(err, LibraryError::TooLarge { budget: 4096, .. }));
    assert!(err.to_string().contains("too large"), "{err}");
    assert!(err.to_string().contains("at most 4 KB"), "{err}");
    assert!(index.library_entries().is_empty());
    assert_eq!(size_text(3 << 20), "3.0 MB");

    // An import keeps the others, and leaves out what it has already.
    let small = item("small", 2.0, "diamond");
    let i = import(&index, vec![big, small.clone(), small], 4096);
    assert_eq!((i.added, i.already, i.too_large), (1, 1, 1));
    assert_eq!(i.updates.len(), 1);
    assert_eq!(ids(&index), ["small"]);
    let again = import(&index, items(&index), 4096);
    assert_eq!((again.added, again.already), (0, 1));

    // Exported as Excalidraw's file, which reads back the same.
    let file = export(&index);
    let back = notekpr_draw::file::read_library(&file, 0.0, &mut Ids::new(9)).unwrap();
    assert_eq!(back, items(&index));
}

#[test]
fn shapes_are_renamed_and_found_by_the_start_of_their_ids() {
    let index = IndexDoc::new();
    for (id, at) in [("abc123", 1.0), ("abd456", 2.0), ("abc", 3.0)] {
        add(&index, &item(id, at, "rectangle"), 1 << 20).unwrap();
    }
    let all = items(&index);
    let found = |refs: &[&str]| {
        find(&all, refs).map(|f| f.iter().map(|i| i.id.as_str()).collect::<Vec<_>>())
    };
    // A whole id wins; a start must be of one alone; in the library's
    // order, once each.
    assert_eq!(found(&["abc"]).unwrap(), ["abc"]);
    assert_eq!(
        found(&["abd", "abc1", "abd456"]).unwrap(),
        ["abd456", "abc123"]
    );
    assert_eq!(found(&["ab"]), Err(LibraryError::Ambiguous("ab".into())));
    assert_eq!(found(&["zz"]), Err(LibraryError::NotFound("zz".into())));
    assert_eq!(found(&[""]), Err(LibraryError::NotFound(String::new())));
    assert!(found(&[]).unwrap().is_empty());

    // Renamed: on one line; blank is no name; the same name changes
    // nothing.
    let u = rename(&index, "abc", Some("  Raised\n bed "), 1 << 20).unwrap();
    assert!(u.is_some());
    let name = |id: &str| items(&index).into_iter().find(|i| i.id == id).unwrap().name;
    assert_eq!(name("abc").as_deref(), Some("Raised bed"));
    assert_eq!(rename(&index, "abc", Some("Raised bed"), 1 << 20), Ok(None));
    rename(&index, "abc", Some("   "), 1 << 20)
        .unwrap()
        .unwrap();
    assert_eq!(name("abc"), None);
    rename(&index, "abc", Some("Bed"), 1 << 20)
        .unwrap()
        .unwrap();
    rename(&index, "abc", None, 1 << 20).unwrap().unwrap();
    assert_eq!(name("abc"), None);
    assert_eq!(
        rename(&index, "nope", Some("x"), 1 << 20),
        Err(LibraryError::NotFound("nope".into()))
    );
    // Everything else stays.
    let after = items(&index);
    assert_eq!(after.len(), 3);
    assert_eq!(
        after.iter().find(|i| i.id == "abc").unwrap().elements,
        all[0].elements
    );
}

#[test]
fn a_file_edited_elsewhere_merges_shape_by_shape() {
    let index = IndexDoc::new();
    for (id, at, shape) in [
        ("keep", 1.0, "rectangle"),
        ("edit", 2.0, "ellipse"),
        ("drop", 3.0, "diamond"),
    ] {
        add(&index, &item(id, at, shape), 1 << 20).unwrap();
    }
    // What the file held when written.
    let base = items(&index);
    // Meanwhile, here: one added, one renamed.
    add(&index, &item("new-here", 4.0, "line"), 1 << 20).unwrap();
    rename(&index, "keep", Some("Kept, renamed here"), 1 << 20).unwrap();

    // The file: "edit" renamed, "drop" taken out, a shape added, one of
    // Excalidraw's added that is saved already (other id, same
    // elements), and the same id twice.
    let mut file = base.clone();
    file.retain(|i| i.id != "drop");
    file.iter_mut().find(|i| i.id == "edit").unwrap().name = Some("Edited in the file".into());
    file.push(item("new-there", 5.0, "arrow"));
    let mut copy = item("new-here", 4.0, "line");
    copy.id = "copy-of-new-here".into();
    file.push(copy);
    file.push(item("new-there", 9.0, "text"));
    let m = merge(&index, &base, &file, 1 << 20);
    assert_eq!(
        (m.added, m.changed, m.removed, m.already, m.too_large),
        (1, 1, 1, 1, 0),
        "{m:?}"
    );
    assert!(m.any());
    let now = items(&index);
    let ids: Vec<&str> = now.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["new-there", "new-here", "edit", "keep"]);
    let named = |id: &str| now.iter().find(|i| i.id == id).unwrap().name.clone();
    assert_eq!(named("edit").as_deref(), Some("Edited in the file"));
    assert_eq!(
        named("keep").as_deref(),
        Some("Kept, renamed here"),
        "the file didn't touch it"
    );
    assert_eq!(
        now[0].elements[0].kind(),
        notekpr_draw::scene::ElementType::Arrow
    );

    // The same file again (nothing changed against itself): nothing.
    let base = file.clone();
    let again = merge(&index, &base, &file, 1 << 20);
    assert_eq!(again, Merged::default());

    // Both sides changed one shape: the file's wins; taken out of the
    // file while renamed here: gone.
    let base = items(&index);
    rename(&index, "edit", Some("Here"), 1 << 20).unwrap();
    rename(&index, "keep", Some("Here too"), 1 << 20).unwrap();
    let mut file = base.clone();
    file.iter_mut().find(|i| i.id == "edit").unwrap().name = Some("There".into());
    file.retain(|i| i.id != "keep");
    let m = merge(&index, &base, &file, 1 << 20);
    assert_eq!((m.changed, m.removed), (1, 1));
    let now = items(&index);
    assert_eq!(
        now.iter().find(|i| i.id == "edit").unwrap().name.as_deref(),
        Some("There")
    );
    assert!(now.iter().all(|i| i.id != "keep"));

    // Every id made new in the file: the shapes stay (under the new
    // ids), not "saved already".
    let base = items(&index);
    let file: Vec<LibraryItem> = base
        .iter()
        .map(|i| LibraryItem {
            id: format!("{}-2", i.id),
            ..i.clone()
        })
        .collect();
    let m = merge(&index, &base, &file, 1 << 20);
    assert_eq!((m.added, m.removed, m.already), (3, 3, 0));
    assert_eq!(items(&index).len(), 3);

    // Too large: left out, the rest goes in.
    let mut big = item("big", 10.0, "text");
    big.elements[0].set("text", json!("x".repeat(5000)));
    let base = items(&index);
    let mut file = base.clone();
    file.push(big);
    file.push(item("small", 11.0, "rectangle"));
    let m = merge(&index, &base, &file, 4096);
    assert_eq!((m.added, m.too_large), (1, 1));

    // An emptied file empties the library.
    let base = items(&index);
    let m = merge(&index, &base, &[], 1 << 20);
    assert_eq!(m.removed, 4);
    assert!(items(&index).is_empty());
}

#[test]
fn index_documents_of_other_releases_keep_what_they_dont_know() {
    // An index from before the library: an old release's document has
    // only the entries' root. It applies library items it is sent and
    // keeps them in its state (its snapshots), never showing them.
    let old = yrs::Doc::new();
    let new = IndexDoc::new();
    new.create("n", "Board.drawing", EntryKind::Drawing, 1);
    add(&new, &item("kept", 1.0, "ellipse"), 1 << 20).unwrap();
    {
        use yrs::updates::decoder::Decode;
        use yrs::{ReadTxn, Transact};
        let _files = old.get_or_insert_map("files");
        let u = yrs::Update::decode_v1(&new.encode_state()).unwrap();
        old.transact_mut().apply_update(u).unwrap();
        let state = old
            .transact()
            .encode_state_as_update_v1(&yrs::StateVector::default());
        let again = IndexDoc::from_updates([state.as_slice()]).unwrap();
        assert_eq!(ids(&again), ["kept"]);
        assert_eq!(again.entries().len(), 1);
    }

    // A root a newer release adds is left alone here, and kept.
    let newer = yrs::Doc::new();
    {
        use yrs::{Map, ReadTxn, Transact};
        let boards = newer.get_or_insert_map("boards");
        boards.insert(&mut newer.transact_mut(), "b", "something new");
        let u = newer
            .transact()
            .encode_state_as_update_v1(&yrs::StateVector::default());
        new.apply_update(&u).unwrap();
    }
    assert_eq!(new.entries().len(), 1);
    assert_eq!(ids(&new), ["kept"]);
    let copy = yrs::Doc::new();
    {
        use yrs::updates::decoder::Decode;
        use yrs::{Map, Transact};
        let boards = copy.get_or_insert_map("boards");
        let u = yrs::Update::decode_v1(&new.encode_state()).unwrap();
        copy.transact_mut().apply_update(u).unwrap();
        assert_eq!(boards.len(&copy.transact()), 1);
    }

    // Values that aren't items are skipped.
    new.put_library_entry("junk", "not json");
    new.put_library_entry("empty", r#"{"elements":[]}"#);
    assert_eq!(ids(&new), ["kept"]);
}

#[test]
fn an_index_without_a_library_encodes_as_before() {
    let old = yrs::Doc::new();
    let _ = old.get_or_insert_map("files");
    let new = IndexDoc::new();
    use yrs::{ReadTxn, Transact};
    assert_eq!(
        new.encode_state(),
        old.transact()
            .encode_state_as_update_v1(&yrs::StateVector::default())
    );
    assert!(items(&new).is_empty());
}
