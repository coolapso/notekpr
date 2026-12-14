use super::*;
use crate::comments::{Action, Record, Signed};
use crate::crypto::Purpose;
use crate::doc::IndexDoc;
use crate::engine::{new_vault, start_sharing};
use crate::protocol::*;

fn up(seq: i64, object_id: &str, payload: Vec<u8>) -> Update {
    Update {
        object_id: object_id.into(),
        seq,
        author_id: "u".into(),
        payload,
        created_at: 0,
        signature: None,
    }
}

#[test]
fn saved_shapes_are_recovered_as_a_library_file() {
    let alice = AccountSecret::generate();
    let meta = VaultMeta::named(crate::quick::NAME);
    let (_, ring) = new_vault(
        &alice,
        "alice",
        &meta,
        1,
        &crate::engine::KemKeys::none(),
        false,
    )
    .unwrap();
    let vid = ring.vault_id().to_string();
    let mut r = VaultReplica::new(&vid, Role::Owner, ring, meta);
    let shapes = notekpr_draw::file::read_library(
        r#"{"type":"excalidrawlib","version":2,"libraryItems":[{"id":"box","status":"unpublished",
                "created":1,"name":"Box","elements":[{"id":"r","type":"rectangle","width":5,"height":5}]}]}"#,
        1.0,
        &mut notekpr_draw::restore::Ids::new(1),
    )
    .unwrap();
    let u = crate::library::add(&r.index, &shapes[0], usize::MAX)
        .unwrap()
        .unwrap();
    r.local_change(INDEX_OBJECT_ID, u).unwrap();
    let people = People {
        names: None,
        owner: None,
    };
    let rv = vault_files(&r, "Quick notes", people, |_| Err("none".into()));
    let file = rv
        .files
        .iter()
        .find(|f| f.path == crate::account_export::SAVED_SHAPES_FILE)
        .expect("the saved shapes");
    let back = notekpr_draw::file::read_library(
        std::str::from_utf8(&file.data).unwrap(),
        0.0,
        &mut notekpr_draw::restore::Ids::new(2),
    )
    .unwrap();
    assert_eq!(back[0].name.as_deref(), Some("Box"));
}

#[test]
fn recovers_notes_attachments_trash_and_shared_notes() {
    let alice = AccountSecret::generate();
    let (create, ring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("Family"),
        1,
        &crate::engine::KemKeys::none(),
        false,
    )
    .unwrap();
    let vid = ring.vault_id().to_string();
    let mut r = VaultReplica::new(&vid, Role::Owner, ring.clone(), VaultMeta::named("Family"));
    let index = IndexDoc::new();
    let mut updates = Vec::new();
    let mut seq = 0;
    let mut push = |r: &mut VaultReplica, o: &str, u: Vec<u8>, updates: &mut Vec<Update>| {
        seq += 1;
        let p = r.local_change(o, u).unwrap();
        updates.push(up(seq, o, p.payload));
    };
    let i1 = index
        .create("n1", "Plans/Trip.md", EntryKind::Note, 1)
        .unwrap();
    push(&mut r, "index", i1, &mut updates);
    let n1 = r
        .notes
        .entry("n1".into())
        .or_default()
        .set_text("Pack sunscreen")
        .unwrap();
    push(&mut r, "n1", n1, &mut updates);
    let i2 = index.create("n2", "Old.md", EntryKind::Note, 1).unwrap();
    push(&mut r, "index", i2, &mut updates);
    let n2 = r
        .notes
        .entry("n2".into())
        .or_default()
        .set_text("old stuff")
        .unwrap();
    push(&mut r, "n2", n2, &mut updates);
    let t = index.trash("n2", 2).unwrap();
    push(&mut r, "index", t, &mut updates);
    let i3 = index
        .create_with(
            "a1",
            "assets/photo.jpg",
            EntryKind::Attachment,
            1,
            Some(3),
            Some("image/jpeg"),
        )
        .unwrap();
    push(&mut r, "index", i3, &mut updates);
    // A hostile path from a collaborator must not escape the vault folder.
    let i4 = index.create("n3", "../../etc/passwd.md", EntryKind::Note, 1);
    if let Some(i4) = i4 {
        push(&mut r, "index", i4, &mut updates);
    }
    let attachment = ring.encrypt(Purpose::Attachment, "a1", b"JPG").unwrap();
    // Comments on n1: Alice's, Bob's reply, and Carol's, which Alice
    // (the owner) deletes.
    let carol = AccountSecret::generate();
    let bob = AccountSecret::generate();
    let on = crate::comments::anchor(&r.notes["n1"], 5, 14).unwrap();
    let signed = |who: &AccountSecret, author: &str, action: Action| {
        Signed::sign(who, &vid, "n1", &Record::new(author, 0, action)).unwrap()
    };
    let first = signed(
        &alice,
        "alice",
        Action::Comment {
            body: "Which one?".into(),
            anchor: on,
        },
    );
    let thread = first.decode().unwrap().id;
    let answer = signed(
        &bob,
        "bob",
        Action::Reply {
            thread: thread.clone(),
            body: "SPF 50".into(),
        },
    );
    let spam = signed(
        &carol,
        "carol",
        Action::Reply {
            thread,
            body: "Buy my sunscreen".into(),
        },
    );
    let delete = signed(
        &alice,
        "alice",
        Action::Delete {
            target: spam.decode().unwrap().id,
        },
    );
    for s in [&first, &answer, &spam, &delete] {
        seq += 1;
        let p = r.local_comment("n1", s).unwrap();
        updates.push(up(seq, "c_n1", p.payload));
    }

    // n1 gets its own key and is shared with Bob.
    let (doc, req) = start_sharing(
        &ring,
        "n1",
        &ObjectMeta::titled("Trip"),
        &r.notes["n1"].encode_state(),
        seq,
    )
    .unwrap();
    let bob_user = PublicUser {
        id: "bob".into(),
        display_name: "Bob".into(),
        email: None,
        kind: PrincipalKind::Human,
        account_key: Some(PublicAccountKey::new(
            "bob",
            1,
            &bob.public(),
            &bob.sign_account_key("bob", 1),
        )),
    };
    let bob_env =
        engine::object_share_envelope(&doc, "n1", &bob_user, &engine::KemKeys::none()).unwrap();
    let share_snapshot = req.snapshot.unwrap();

    let rk = RecoveryKey::generate();
    let export = EncryptedExport {
        format: EXPORT_FORMAT,
        user_id: "alice".into(),
        created_at: 0,
        recovery_envelope: Some(rk.wrap_account(&alice, "alice")),
        vaults: vec![ExportedVault {
            vault_id: vid.clone(),
            role: Role::Owner,
            encrypted_meta: create.encrypted_meta.clone(),
            keys: VaultKeysResponse {
                current_epoch: 1,
                envelopes: vec![create.key_envelope.clone()],
                chain: vec![],
                objects: vec![ObjectKeyEnvelope {
                    object_id: "n1".into(),
                    epoch: req.epoch,
                    envelope: req.vault_envelope.clone(),
                }],
                object_chain: vec![],
                shared: None,
                share_from: Default::default(),
            },
            changes: ChangesResponse {
                updates,
                snapshots: vec![],
                purged: vec![],
                restored: vec![],
                head_seq: seq,
                has_more: false,
                next_since: seq,
            },
            attachments: vec![ExportedAttachment {
                id: "a1".into(),
                data: attachment,
            }],
            owner_id: Some("alice".into()),
            member_log: vec![],
        }],
        shared_notes: vec![],
        users: vec![ExportedUser {
            id: "alice".into(),
            display_name: "Alice".into(),
        }],
        prefs: None,
    };

    let account = unlock_with_recovery_key(&export, &rk.to_display()).unwrap();
    let got = decrypt_export(&account, &export);
    assert_eq!(got.len(), 1);
    let v = &got[0];
    // (Made by hand without a membership log: nothing to check it by.)
    assert_eq!(v.name, format!("Family{UNCHECKED}"));
    let file = |p: &str| v.files.iter().find(|f| f.path == p).map(|f| f.data.clone());
    assert_eq!(
        file("Plans/Trip.md").as_deref(),
        Some(&b"Pack sunscreen"[..])
    );
    assert_eq!(file("_trash/Old.md").as_deref(), Some(&b"old stuff"[..]));
    assert_eq!(file("assets/photo.jpg").as_deref(), Some(&b"JPG"[..]));
    // The note's comments, with names where known; what the owner
    // deleted stays deleted.
    let md = String::from_utf8(file("_comments/Plans/Trip.md").unwrap()).unwrap();
    assert!(
        md.starts_with("# Comments on Trip\n\n## On “sunscreen”"),
        "{md}"
    );
    assert!(
        md.contains("**Alice** · ") && md.contains("> Which one?"),
        "{md}"
    );
    assert!(
        md.contains("**bob** · reply") && md.contains("> SPF 50"),
        "{md}"
    );
    assert!(!md.contains("Buy my"), "{md}");
    assert!(
        v.files
            .iter()
            .all(|f| !f.path.contains("..") && !f.path.starts_with('/'))
    );
    assert!(unlock_with_recovery_key(&export, &RecoveryKey::generate().to_display()).is_err());

    // Bob's export of the note shared with him, with a comment from
    // after it was shared.
    r.doc_keys.insert("n1".into(), doc.clone());
    let later = signed(
        &alice,
        "alice",
        Action::Comment {
            body: "Bring two".into(),
            anchor: crate::comments::anchor(&r.notes["n1"], 0, 4).unwrap(),
        },
    );
    let carried = up(
        seq + 1,
        "c_n1",
        r.local_comment("n1", &later).unwrap().payload,
    );
    let bob_export = EncryptedExport {
        format: EXPORT_FORMAT,
        user_id: "bob".into(),
        created_at: 0,
        recovery_envelope: None,
        vaults: vec![],
        shared_notes: vec![ExportedSharedNote {
            vault_id: vid.clone(),
            keys: ObjectKeysResponse {
                object_id: "n1".into(),
                role: Role::Viewer,
                current_epoch: req.epoch,
                envelopes: vec![bob_env],
                chain: vec![],
                encrypted_meta: Some(req.encrypted_meta.clone()),
                member_envelopes: vec![],
                shared: None,
                signer_proof: vec![],
            },
            changes: ChangesResponse {
                updates: vec![carried],
                snapshots: vec![Snapshot {
                    id: share_snapshot.snapshot_id.clone(),
                    object_id: "n1".into(),
                    covers_seq: share_snapshot.covers_seq,
                    author_id: "alice".into(),
                    payload: share_snapshot.payload.clone(),
                    created_at: 0,
                    signature: None,
                }],
                purged: vec![],
                restored: vec![],
                head_seq: seq + 1,
                has_more: false,
                next_since: seq + 1,
            },
            owner_id: Some("alice".into()),
        }],
        users: vec![],
        prefs: None,
    };
    let got = decrypt_export(&bob, &bob_export);
    assert_eq!(got[0].name, format!("{SHARED_DIR}{UNCHECKED}"));
    let paths: Vec<&str> = got[0].files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["_comments/Trip.md", "Trip.md"]);
    assert_eq!(got[0].files[1].data, b"Pack sunscreen");
    let md = String::from_utf8(got[0].files[0].data.clone()).unwrap();
    assert!(
        md.contains("## On “Pack”") && md.contains("**alice**") && !md.contains("Which one"),
        "only what was written after sharing: {md}"
    );
}
