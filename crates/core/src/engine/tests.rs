use super::replica::MAX_DEFERRED;
use super::*;
use crate::crypto::Purpose;
use crate::doc::{EntryKind, NoteDoc};
use crate::keys::{self, RecoveryKey, VaultKey};
use crate::protocol::*;

#[test]
fn a_shared_notes_icon_reaches_its_recipients() {
    let mut ring = VaultKeyring::new("v");
    ring.insert(1, VaultKey::generate());
    let meta = ObjectMeta {
        title: "Trip".into(),
        icon: Some("🏖️".into()),
        picture: None,
    };
    let (doc, req) = start_sharing(&ring, "n", &meta, &[], 0).unwrap();
    assert_eq!(
        ObjectMeta::decrypt(&doc, "n", &req.encrypted_meta).unwrap(),
        meta
    );
    // So does a picture: the largest, with a long title, fits the
    // server's limit for a note's metadata.
    let size = Picture::ENTRY;
    let pictured = ObjectMeta {
        title: "t".repeat(255),
        icon: None,
        picture: Some(Picture::new("image/png", vec![7; size.bytes], size).unwrap()),
    };
    let ct = pictured.encrypt(&doc, "n").unwrap();
    assert!(ct.len() <= 16 * 1024, "{} bytes", ct.len());
    assert_eq!(ObjectMeta::decrypt(&doc, "n", &ct).unwrap(), pictured);
    // One breaking the rules isn't shown.
    let mut big = pictured.clone();
    big.picture.as_mut().unwrap().data.push(0);
    let ct = big.encrypt(&doc, "n").unwrap();
    assert_eq!(ObjectMeta::decrypt(&doc, "n", &ct).unwrap().picture, None);
    // What an entry shows, recipients see.
    let ix = crate::doc::IndexDoc::new();
    ix.create("n", "Trip.md", EntryKind::Note, 1);
    ix.set_picture("n", pictured.picture.as_ref().unwrap());
    let of = ObjectMeta::of(&ix.get("n").unwrap());
    assert_eq!((of.icon, of.picture), (None, pictured.picture.clone()));
    // Metadata from before icons reads; an icon breaking the rules is dropped.
    let old = doc
        .encrypt(Purpose::ObjectMeta, "n", br#"{"title":"Trip"}"#)
        .unwrap();
    assert_eq!(
        ObjectMeta::decrypt(&doc, "n", &old).unwrap(),
        ObjectMeta::titled("Trip")
    );
    let long = format!(r#"{{"title":"Trip","icon":"{}"}}"#, "x".repeat(40));
    let bad = doc
        .encrypt(Purpose::ObjectMeta, "n", long.as_bytes())
        .unwrap();
    assert_eq!(ObjectMeta::decrypt(&doc, "n", &bad).unwrap().icon, None);
}

#[test]
fn vault_icon_and_picture() {
    let mut ring = VaultKeyring::new("v");
    ring.insert(1, VaultKey::generate());
    // Metadata from before icons and pictures still reads.
    let old = ring.encrypt_meta(br#"{"name":"Home"}"#).unwrap();
    assert_eq!(
        VaultMeta::decrypt(&ring, &old).unwrap(),
        VaultMeta::named("Home")
    );

    let mut meta = VaultMeta::named(&"n".repeat(200));
    meta.set_icon("  🏡\n").unwrap();
    assert_eq!(meta.icon.as_deref(), Some("🏡"));
    // A family emoji is one icon of several characters.
    meta.set_icon("👨‍👩‍👧‍👦").unwrap();
    assert!(
        meta.set_icon(&"x".repeat(crate::doc::MAX_ICON_CHARS + 1))
            .is_err()
    );
    meta.set_icon(" ").unwrap();
    assert_eq!(meta.icon, None);

    let size = Picture::VAULT;
    assert!(Picture::new("image/svg+xml", vec![1], size).is_err());
    assert!(Picture::new("image/png", vec![], size).is_err());
    assert!(Picture::new("image/png", vec![0; size.bytes + 1], size).is_err());
    // The largest picture, a long name and an icon fit the server's limit.
    meta.set_icon("👨‍👩‍👧‍👦").unwrap();
    meta.picture = Some(Picture::new("image/webp", vec![0xff; size.bytes], size).unwrap());
    let ct = meta.encrypt(&ring).unwrap();
    assert!(ct.len() <= 16 * 1024, "{} bytes", ct.len());
    assert_eq!(VaultMeta::decrypt(&ring, &ct).unwrap(), meta);
}

#[test]
fn content_by_an_author_the_log_doesnt_know_yet_waits_for_it() {
    use crate::memberlog::{self, LogBody, LogEntry, LogMember, LogState, key_commitment};
    let alice = AccountSecret::generate();
    let bob = AccountSecret::generate();
    let mut ring = VaultKeyring::new("v");
    ring.insert(1, VaultKey::generate());
    let mut log = vec![LogEntry::sign(
        &alice,
        "alice",
        "v",
        None,
        LogBody::Create {
            owner: LogMember::new("alice", Role::Owner, &alice.public()),
            key_commit: key_commitment("v", 1, ring.get(1).unwrap()),
        },
        1,
    )];
    let next = |log: &mut Vec<LogEntry>, body| {
        let e = LogEntry::sign(&alice, "alice", "v", log.last(), body, 2);
        log.push(e);
    };
    next(&mut log, LogBody::RequireSigned { from_seq: 0 });
    let before_bob = LogState::verify("v", &alice.public(), &log)
        .unwrap()
        .authors();
    next(
        &mut log,
        LogBody::Add {
            member: LogMember::new("bob", Role::Editor, &bob.public()),
        },
    );
    let with_bob = LogState::verify("v", &alice.public(), &log)
        .unwrap()
        .authors();

    let mut r = VaultReplica::new("v", Role::Owner, ring.clone(), VaultMeta::named("V"));
    r.set_authors(Some(before_bob.clone()));
    let n = NoteDoc::new();
    let payload = ring
        .encrypt(Purpose::Update, "n1", &n.set_text("by bob").unwrap())
        .unwrap();
    let u = Update {
        object_id: "n1".into(),
        seq: 1,
        author_id: "bob".into(),
        signature: Some(memberlog::sign_update(&bob, "v", "n1", &payload)),
        payload,
        created_at: 0,
    };
    assert!(r.apply_update(&u).is_err());
    assert!(r.needs_log());
    assert_eq!(r.seq, 0, "the cursor waits for it");
    // A fresh log knows Bob: his change is applied.
    let (a, errors) = r.set_authors(Some(with_bob));
    assert!(errors.is_empty() && a.objects.contains("n1"));
    assert_eq!(r.note_text("n1"), "by bob");
    assert!(!r.needs_log());

    // Checked against a fresh log that still doesn't allow it: refused,
    // and the cursor moves on.
    let mut r2 = VaultReplica::new("v", Role::Owner, ring, VaultMeta::named("V"));
    r2.set_authors(Some(before_bob.clone()));
    assert!(r2.apply_update(&u).is_err());
    let (_, errors) = r2.set_authors(Some(before_bob));
    assert_eq!(errors.len(), 1);
    assert!(!r2.needs_log() && r2.dropped.is_empty());
    assert_eq!(r2.note_text("n1"), "");
}

fn member(user_id: &str, account: &AccountSecret, role: Role, has_key: bool) -> MemberInfo {
    MemberInfo {
        user: PublicUser {
            id: user_id.into(),
            display_name: user_id.into(),
            email: None,
            kind: PrincipalKind::Human,
            account_key: Some(PublicAccountKey::new(
                user_id,
                1,
                &account.public(),
                &account.sign_account_key(user_id, 1),
            )),
        },
        role,
        has_current_key: has_key,
        added_at: 0,
        added_by: None,
    }
}

#[test]
fn replica_roundtrip_with_rotation() {
    let alice = AccountSecret::generate();
    let bob = AccountSecret::generate();
    let (req, mut ring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("Home"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let mut a = VaultReplica::new(&req.id, Role::Owner, ring.clone(), VaultMeta::named("Home"));
    let up = a.index.create("n1", "A.md", EntryKind::Note, 1).unwrap();
    let p1 = a.local_change(INDEX_OBJECT_ID, up).unwrap();
    let note = a.notes.entry("n1".into()).or_default();
    let up = note.set_text("hello").unwrap();
    let p2 = a.local_change("n1", up).unwrap();
    assert_eq!(a.pending.len(), 2);
    a.ack(
        &[PushResult {
            client_update_id: p1.client_update_id.clone(),
            seq: 1,
        }],
        true,
    );
    a.ack(
        &[PushResult {
            client_update_id: p2.client_update_id.clone(),
            seq: 2,
        }],
        true,
    );
    assert!(a.pending.is_empty());

    // Bob gets the key via a share envelope and replays the log.
    let bob_user = member("bob", &bob, Role::Editor, false);
    let env = share_envelope(&ring, &bob_user.user, &KemKeys::none()).unwrap();
    let resp = VaultKeysResponse {
        current_epoch: 1,
        envelopes: vec![env],
        chain: vec![],
        objects: vec![],
        object_chain: vec![],
        shared: None,
        share_from: Default::default(),
    };
    let bring = keyring_from_response(&bob, "bob", &req.id, &resp).unwrap();
    let mut b = VaultReplica::new(&req.id, Role::Editor, bring, VaultMeta::default());
    let ch = ChangesResponse {
        updates: vec![
            Update {
                object_id: p1.object_id.clone(),
                seq: 1,
                author_id: "alice".into(),
                payload: p1.payload.clone(),
                created_at: 0,
                signature: None,
            },
            Update {
                object_id: p2.object_id.clone(),
                seq: 2,
                author_id: "alice".into(),
                payload: p2.payload.clone(),
                created_at: 0,
                signature: None,
            },
        ],
        snapshots: vec![],
        purged: vec![],
        restored: vec![],
        head_seq: 2,
        has_more: false,
        next_since: 2,
    };
    let (applied, errs) = b.apply_changes(&ch);
    assert!(errs.is_empty());
    assert!(applied.index_changed && applied.objects.contains("n1"));
    assert_eq!(b.note_text("n1"), "hello");
    assert_eq!(b.seq, 2);

    // Rotation for remaining members; new writes use epoch 2.
    let members = vec![
        member("alice", &alice, Role::Owner, true),
        member("bob", &bob, Role::Editor, true),
    ];
    let rot = rotate(
        &mut ring,
        &members,
        &VaultMeta::named("Home"),
        &KemKeys::none(),
    )
    .unwrap();
    assert_eq!(rot.new_epoch, 2);
    assert_eq!(rot.envelopes.len(), 2);
    let resp = VaultKeysResponse {
        current_epoch: 2,
        envelopes: vec![
            rot.envelopes
                .iter()
                .find(|e| e.user_id == "bob")
                .unwrap()
                .clone(),
        ],
        chain: vec![ChainLink {
            epoch: 2,
            link: rot.chain_link.clone(),
        }],
        objects: vec![],
        object_chain: vec![],
        shared: None,
        share_from: Default::default(),
    };
    let bring2 = keyring_from_response(&bob, "bob", &req.id, &resp).unwrap();
    assert_eq!(bring2.epochs().collect::<Vec<_>>(), vec![1, 2]);
    assert_eq!(
        VaultMeta::decrypt(&bring2, &rot.encrypted_meta)
            .unwrap()
            .name,
        "Home"
    );

    // Rollback detection.
    assert!(!b.observe_head(5));
    assert!(b.observe_head(3));
}

#[test]
fn note_sharing_keys() {
    let alice = AccountSecret::generate();
    let bob = AccountSecret::generate();
    let carol = AccountSecret::generate();
    let user = |id: &str, a: &AccountSecret| member(id, a, Role::Viewer, true).user;
    let (vreq, vring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("Private"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let mut a = VaultReplica::new(
        &vreq.id,
        Role::Owner,
        vring.clone(),
        VaultMeta::named("Private"),
    );
    a.seq = 3;
    let note = a.notes.entry("n".into()).or_default();
    note.set_text("hello bob").unwrap();
    let state = note.encode_state();
    let (ring, req) =
        start_sharing(&vring, "n", &ObjectMeta::titled("Hello"), &state, a.seq).unwrap();
    a.doc_keys.insert("n".into(), ring.clone());
    let env = object_share_envelope(&ring, "n", &user("bob", &bob), &KemKeys::none()).unwrap();

    // Bob builds his ring from the object keys response and reads the snapshot.
    let resp = ObjectKeysResponse {
        object_id: "n".into(),
        role: Role::Editor,
        current_epoch: req.epoch,
        envelopes: vec![env],
        chain: vec![],
        encrypted_meta: Some(req.encrypted_meta.clone()),
        member_envelopes: vec![],
        shared: None,
        signer_proof: vec![],
    };
    let bring = object_keyring_for_recipient(&bob, "bob", &vreq.id, &resp, None).unwrap();
    assert_eq!(
        ObjectMeta::decrypt(&bring, "n", &req.encrypted_meta)
            .unwrap()
            .title,
        "Hello"
    );
    let mut b = VaultReplica::for_shared_notes(&vreq.id);
    b.role = Role::Editor;
    b.doc_keys.insert("n".into(), bring);
    let snap = req.snapshot.clone().unwrap();
    b.apply_snapshot(&Snapshot {
        id: snap.snapshot_id,
        object_id: "n".into(),
        covers_seq: 3,
        author_id: "alice".into(),
        payload: snap.payload,
        created_at: 0,
        signature: None,
    })
    .unwrap();
    assert_eq!(b.note_text("n"), "hello bob");
    // Bob's edit is encrypted with the document key and Alice can read it.
    let up = b.notes.get("n").unwrap().set_text("hello bob!").unwrap();
    let p = b.local_change("n", up).unwrap();
    assert!(keys::is_doc_epoch(
        crate::crypto::sym_epoch(&p.payload).unwrap()
    ));
    a.apply_update(&Update {
        object_id: "n".into(),
        seq: 4,
        author_id: "bob".into(),
        payload: p.payload.clone(),
        created_at: 0,
        signature: None,
    })
    .unwrap();
    assert_eq!(a.note_text("n"), "hello bob!");
    // Bob cannot read the vault index or other notes.
    let ix = a
        .index
        .create("m", "Secret.md", crate::doc::EntryKind::Note, 1)
        .unwrap();
    let other = a.local_change(INDEX_OBJECT_ID, ix).unwrap();
    assert!(
        b.decrypt_object(Purpose::Update, INDEX_OBJECT_ID, &other.payload)
            .is_err()
    );
    assert!(!b.can_write() || b.compaction_candidates().is_empty());

    // Members get the document key through the vault keys response.
    let vresp = VaultKeysResponse {
        current_epoch: 1,
        envelopes: vec![],
        chain: vec![],
        objects: vec![ObjectKeyEnvelope {
            object_id: "n".into(),
            epoch: req.epoch,
            envelope: req.vault_envelope.clone(),
        }],
        object_chain: vec![],
        shared: None,
        share_from: Default::default(),
    };
    let rings = object_keyrings(&vring, &vresp);
    assert!(
        !rings["n"]
            .decrypt(Purpose::Update, "n", &p.payload)
            .unwrap()
            .is_empty()
    );

    // Rotation for Carol only: Bob's old ring can't read new content.
    let (next, rot) = rotate_object_key(
        &vring,
        &ring,
        "n",
        &ObjectMeta::titled("Hello"),
        &[user("carol", &carol)],
        &KemKeys::none(),
    )
    .unwrap();
    assert_eq!(rot.envelopes.len(), 1);
    a.doc_keys.insert("n".into(), next);
    let up = a
        .notes
        .get("n")
        .unwrap()
        .set_text("only carol now")
        .unwrap();
    let p2 = a.local_change("n", up).unwrap();
    assert!(b.decrypt_object(Purpose::Update, "n", &p2.payload).is_err());
    let resp = ObjectKeysResponse {
        object_id: "n".into(),
        role: Role::Viewer,
        current_epoch: rot.epoch,
        envelopes: rot.envelopes.clone(),
        chain: vec![ChainLink {
            epoch: rot.epoch,
            link: rot.chain_link.clone().unwrap(),
        }],
        encrypted_meta: None,
        member_envelopes: vec![],
        shared: None,
        signer_proof: vec![],
    };
    let cring = object_keyring_for_recipient(&carol, "carol", &vreq.id, &resp, None).unwrap();
    assert_eq!(cring.epochs().count(), 2);
    assert!(cring.decrypt(Purpose::Update, "n", &p.payload).is_ok());
    assert!(cring.decrypt(Purpose::Update, "n", &p2.payload).is_ok());
}

#[test]
fn comments_round_trip() {
    use crate::comments::{Action, Record, Signed, Trust, anchor};
    let alice = AccountSecret::generate();
    let carol = AccountSecret::generate();
    let (vreq, vring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("Home"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let v = vreq.id.clone();
    let mut a = VaultReplica::new(&v, Role::Owner, vring.clone(), VaultMeta::named("Home"));
    a.seq = 4;
    let note = a.notes.entry("n".into()).or_default();
    note.set_text("Buy milk and bread").unwrap();
    let comment = Record::new(
        "alice",
        1,
        Action::Comment {
            body: "Oat milk?".into(),
            anchor: anchor(note, 4, 8).unwrap(),
        },
    );
    let key_of = |u: &str| match u {
        "alice" => Some(alice.public()),
        "carol" => Some(carol.public()),
        _ => None,
    };
    let update = |p: &PushUpdate, seq: i64, by: &str| Update {
        object_id: p.object_id.clone(),
        seq,
        author_id: by.into(),
        payload: p.payload.clone(),
        created_at: 0,
        signature: None,
    };
    let ack = |r: &mut VaultReplica, p: &PushUpdate, seq: i64| {
        r.ack(
            &[PushResult {
                client_update_id: p.client_update_id.clone(),
                seq,
            }],
            true,
        )
    };

    // Sent: shown at once, stored once acknowledged.
    let p1 = a
        .local_comment("n", &Signed::sign(&alice, &v, "n", &comment).unwrap())
        .unwrap();
    assert_eq!(p1.object_id, "c_n");
    let th = a.comment_threads("n", key_of, |u| u == "alice");
    assert_eq!((th.len(), th[0].root.pending), (1, true));
    ack(&mut a, &p1, 5);
    let th = a.comment_threads("n", key_of, |u| u == "alice");
    assert_eq!(
        (th[0].root.pending, th[0].root.trust),
        (false, Trust::Verified)
    );
    assert!(a.compaction_candidates().is_empty() && a.snapshot_request("c_n").is_err());

    // Another member reads it.
    let mut b = VaultReplica::new(&v, Role::Viewer, vring.clone(), VaultMeta::default());
    let applied = b.apply_update(&update(&p1, 5, "alice")).unwrap();
    assert!(applied.comments.contains("n") && applied.objects.is_empty());
    let th = b.comment_threads("n", key_of, |_| false);
    assert_eq!(th[0].root.body, "Oat milk?");
    // Without a known key for its author it shows, unconfirmed.
    assert_eq!(
        b.comment_threads("n", |_| None, |_| false)[0].root.trust,
        Trust::Unknown
    );

    // Shared with Carol, with its comments: they go again under the
    // note's key, once.
    let state = a.notes["n"].encode_state();
    let (ring, req) =
        start_sharing(&vring, "n", &ObjectMeta::titled("Shop"), &state, a.seq).unwrap();
    a.doc_keys.insert("n".into(), ring.clone());
    assert!(a.carry_comments("n").is_err(), "not shared yet");
    a.shared.insert("n".into());
    a.share_from.insert("n".into(), req.epoch);
    let carried = a.carry_comments("n").unwrap();
    assert_eq!(carried.len(), 1);
    assert!(keys::is_doc_epoch(
        crate::crypto::sym_epoch(&carried[0].payload).unwrap()
    ));
    ack(&mut a, &carried[0], 6);
    assert!(a.carry_comments("n").unwrap().is_empty());
    assert_eq!(a.comment_threads("n", key_of, |_| false).len(), 1);

    let env = object_share_envelope(
        &ring,
        "n",
        &member("carol", &carol, Role::Viewer, true).user,
        &KemKeys::none(),
    )
    .unwrap();
    let resp = ObjectKeysResponse {
        object_id: "n".into(),
        role: Role::Viewer,
        current_epoch: req.epoch,
        envelopes: vec![env],
        chain: vec![],
        encrypted_meta: Some(req.encrypted_meta.clone()),
        member_envelopes: vec![],
        shared: None,
        signer_proof: vec![],
    };
    let cring = object_keyring_for_recipient(&carol, "carol", &v, &resp, None).unwrap();
    let mut c = VaultReplica::for_shared_notes(&v);
    c.doc_keys.insert("n".into(), cring);
    // The copy under the vault key isn't hers to read; the carried one is.
    assert!(c.apply_update(&update(&p1, 5, "alice")).is_err());
    c.apply_update(&update(&carried[0], 6, "alice")).unwrap();
    assert_eq!(c.comment_threads("n", key_of, |_| false).len(), 1);
    // She replies (a viewer), under the note's key; Alice reads it.
    let reply = Record::new(
        "carol",
        2,
        Action::Reply {
            thread: comment.id.clone(),
            body: "Yes please".into(),
        },
    );
    let p3 = c
        .local_comment("n", &Signed::sign(&carol, &v, "n", &reply).unwrap())
        .unwrap();
    a.apply_update(&update(&p3, 7, "carol")).unwrap();
    let th = a.comment_threads("n", key_of, |_| false);
    assert_eq!(th[0].replies[0].body, "Yes please");

    // Purged with the note.
    let applied = a.apply_purge("n", 8);
    assert!(applied.purged.contains("n") && !a.comments.contains_key("n"));
}

#[test]
fn no_snapshot_covers_content_waiting_for_a_key() {
    let alice = AccountSecret::generate();
    let (_, ring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("V"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let mut a = VaultReplica::new(
        ring.vault_id(),
        Role::Owner,
        ring.clone(),
        VaultMeta::default(),
    );
    let mut b = VaultReplica::new(
        ring.vault_id(),
        Role::Editor,
        ring.clone(),
        VaultMeta::default(),
    );
    let base = a
        .notes
        .entry("n".into())
        .or_default()
        .set_text("one")
        .unwrap();
    let p0 = a.local_change("n", base).unwrap();
    let up = |seq, payload| Update {
        object_id: "n".into(),
        seq,
        author_id: "a".into(),
        payload,
        created_at: 0,
        signature: None,
    };
    b.apply_update(&up(1, p0.payload)).unwrap();
    let (doc, _) = start_sharing(
        &ring,
        "n",
        &ObjectMeta::titled("N"),
        &a.notes["n"].encode_state(),
        1,
    )
    .unwrap();
    a.doc_keys.insert("n".into(), doc.clone());
    let u2 = a.notes.get("n").unwrap().set_text("one two").unwrap();
    let p1 = a.local_change("n", u2).unwrap();
    assert!(b.apply_update(&up(2, p1.payload)).is_err());
    b.since_snapshot.insert("n".into(), COMPACT_AFTER);
    // Bob's state lacks update 2 although his seq counts it.
    assert!(b.snapshot_request("n").is_err());
    assert!(!b.compaction_candidates().contains(&"n".to_string()));
    b.doc_keys.insert("n".into(), doc);
    b.retry_deferred();
    assert!(b.snapshot_request("n").is_ok());
}

#[test]
fn an_undone_deletion_brings_the_note_back_once_its_changes_are_fetched() {
    let alice = AccountSecret::generate();
    let (_, ring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("V"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let mut a = VaultReplica::new(
        ring.vault_id(),
        Role::Owner,
        ring.clone(),
        VaultMeta::default(),
    );
    let mut b = VaultReplica::new(
        ring.vault_id(),
        Role::Editor,
        ring.clone(),
        VaultMeta::default(),
    );
    let u = a
        .notes
        .entry("n".into())
        .or_default()
        .set_text("kept")
        .unwrap();
    let p = a.local_change("n", u).unwrap();
    let update = Update {
        object_id: "n".into(),
        seq: 1,
        author_id: "a".into(),
        payload: p.payload,
        created_at: 0,
        signature: None,
    };
    b.apply_update(&update).unwrap();
    b.apply_purge("n", 2);
    assert!(!b.notes.contains_key("n") && b.purged.contains("n"));
    // Undone at 3; the stream goes on at 4.
    let applied = b.apply_restore("n", 3);
    assert!(applied.restored.contains("n") && !b.purged.contains("n"));
    b.synced(4);
    assert_eq!(b.seq, 2, "the cursor waits for the note's content");
    assert!(!b.is_complete("n"));
    let page = ChangesResponse {
        updates: vec![update],
        snapshots: vec![],
        purged: vec![],
        restored: vec![],
        head_seq: 4,
        has_more: false,
        next_since: 4,
    };
    let (got, errors) = b.apply_restored("n", &page);
    assert!(errors.is_empty() && got.objects.contains("n"));
    assert_eq!(b.note_text("n"), "kept");
    assert_eq!(b.seq, 2, "not before every page is in");
    b.restored("n");
    assert_eq!(b.seq, 3);
    assert!(b.is_complete("n") && b.restoring.is_empty());
}

#[test]
fn deletions_and_undos_in_one_page_apply_in_order() {
    let ring = VaultKeyring::new("v");
    let page = |purged: &[(&str, i64)], restored: &[(&str, i64)]| ChangesResponse {
        updates: vec![],
        snapshots: vec![],
        purged: purged
            .iter()
            .map(|(o, seq)| PurgedObject {
                object_id: o.to_string(),
                seq: *seq,
            })
            .collect(),
        restored: restored
            .iter()
            .map(|(o, seq)| RestoredObject {
                object_id: o.to_string(),
                seq: *seq,
            })
            .collect(),
        head_seq: 9,
        has_more: false,
        next_since: 9,
    };
    // Deleted, then undone: back (to be fetched).
    let mut r = VaultReplica::new("v", Role::Editor, ring.clone(), VaultMeta::default());
    let (a, _) = r.apply_changes(&page(&[("n", 2)], &[("n", 5)]));
    assert!(!r.purged.contains("n") && a.restored.contains("n"));
    assert_eq!(r.seq, 4);
    // Undone, then deleted again: gone.
    let mut r = VaultReplica::new("v", Role::Editor, ring, VaultMeta::default());
    r.apply_changes(&page(&[("n", 7)], &[("n", 5)]));
    assert!(r.purged.contains("n") && r.restoring.is_empty());
    assert_eq!(r.seq, 9);
}

#[test]
fn updates_that_cannot_be_kept_are_fetched_again() {
    let alice = AccountSecret::generate();
    let (_, ring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("V"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let mut a = VaultReplica::new(
        ring.vault_id(),
        Role::Owner,
        ring.clone(),
        VaultMeta::default(),
    );
    let mut b = VaultReplica::new(
        ring.vault_id(),
        Role::Editor,
        ring.clone(),
        VaultMeta::default(),
    );
    let (doc, _) = start_sharing(&ring, "n", &ObjectMeta::titled("N"), &[], 0).unwrap();
    a.doc_keys.insert("n".into(), doc);
    let note = a.notes.entry("n".into()).or_default();
    let u = note.set_text("x").unwrap();
    let p = a.local_change("n", u).unwrap();
    let up = |seq: i64| Update {
        object_id: "n".into(),
        seq,
        author_id: "a".into(),
        payload: p.payload.clone(),
        created_at: 0,
        signature: None,
    };
    // Fill the deferral queue, then one more update can't be kept.
    for seq in 1..=MAX_DEFERRED as i64 {
        assert!(b.apply_update(&up(seq)).is_err());
    }
    assert_eq!(b.seq, MAX_DEFERRED as i64);
    let first_dropped = MAX_DEFERRED as i64 + 1;
    assert!(b.apply_update(&up(first_dropped)).is_err());
    assert!(b.apply_update(&up(first_dropped + 1)).is_err());
    // seq stays before the dropped update, also when the server says it's synced.
    b.synced(first_dropped + 10);
    assert_eq!(b.seq, first_dropped - 1);
    // Another note can have the same number (notes shared with us count
    // in their own positions): applying it doesn't forget the dropped one.
    let (other, _) = start_sharing(&ring, "m", &ObjectMeta::titled("M"), &[], 0).unwrap();
    a.doc_keys.insert("m".into(), other.clone());
    b.doc_keys.insert("m".into(), other);
    let m = a.notes.entry("m".into()).or_default();
    let u = m.set_text("y").unwrap();
    let p = a.local_change("m", u).unwrap();
    b.apply_update(&Update {
        object_id: "m".into(),
        seq: first_dropped,
        payload: p.payload,
        ..up(first_dropped)
    })
    .unwrap();
    assert!(b.dropped.contains(&(first_dropped, "n".into())));
    b.synced(first_dropped + 10);
    assert_eq!(b.seq, first_dropped - 1);
}

#[test]
fn content_waiting_for_keys_is_replayed() {
    let alice = AccountSecret::generate();
    let (_, ring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("V"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let mut a = VaultReplica::new(
        ring.vault_id(),
        Role::Owner,
        ring.clone(),
        VaultMeta::default(),
    );
    let mut b = VaultReplica::new(
        ring.vault_id(),
        Role::Editor,
        ring.clone(),
        VaultMeta::default(),
    );
    let n = a.notes.entry("n".into()).or_default();
    let base = n.set_text("one").unwrap();
    let p0 = a.local_change("n", base).unwrap();
    b.apply_update(&Update {
        object_id: "n".into(),
        seq: 1,
        author_id: "a".into(),
        payload: p0.payload,
        created_at: 0,
        signature: None,
    })
    .unwrap();
    // Alice gives the note its own key; Bob receives an update before the key.
    let (doc, _) = start_sharing(
        &ring,
        "n",
        &ObjectMeta::titled("N"),
        &a.notes["n"].encode_state(),
        1,
    )
    .unwrap();
    a.doc_keys.insert("n".into(), doc.clone());
    let up = a.notes.get("n").unwrap().set_text("one two").unwrap();
    let p1 = a.local_change("n", up).unwrap();
    let e = b
        .apply_update(&Update {
            object_id: "n".into(),
            seq: 2,
            author_id: "a".into(),
            payload: p1.payload,
            created_at: 0,
            signature: None,
        })
        .unwrap_err();
    assert!(missing_key(&e));
    assert!(b.needs_keys());
    assert_eq!(b.seq, 2);
    // In a catch-up page, content kept for later isn't reported as unreadable.
    let up = a.notes.get("n").unwrap().set_text("one two three").unwrap();
    let p2 = a.local_change("n", up).unwrap();
    let page = ChangesResponse {
        updates: vec![Update {
            object_id: "n".into(),
            seq: 3,
            author_id: "a".into(),
            payload: p2.payload,
            created_at: 0,
            signature: None,
        }],
        snapshots: vec![],
        purged: vec![],
        restored: vec![],
        head_seq: 3,
        has_more: false,
        next_since: 3,
    };
    let (_, errs) = b.apply_changes(&page);
    assert!(errs.is_empty(), "{errs:?}");
    assert_eq!(b.deferred.len(), 2);
    b.doc_keys.insert("n".into(), doc);
    let (applied, errs) = b.retry_deferred();
    assert!(errs.is_empty());
    assert!(applied.objects.contains("n"));
    assert_eq!(b.note_text("n"), "one two three");
    assert!(!b.needs_keys());
}

#[test]
fn a_device_accepts_only_the_account_it_was_approved_for() {
    let real = AccountSecret::generate();
    let fake = AccountSecret::generate();
    let key = PublicAccountKey::new("u1", 1, &real.public(), &real.sign_account_key("u1", 1));
    let expected = published_account("u1", &key).unwrap();
    assert!(published_account("u2", &key).is_err());
    assert!(check_approved_account(&real, &expected).is_ok());
    // The server could encrypt its own secret to the device's public key.
    assert!(check_approved_account(&fake, &expected).is_err());
}

#[test]
fn pins() {
    let mut p = BTreeMap::new();
    assert_eq!(check_pin(&mut p, "u", "A"), PinStatus::New);
    assert_eq!(check_pin(&mut p, "u", "A"), PinStatus::Match);
    assert_eq!(check_pin(&mut p, "u", "B"), PinStatus::Changed);
}

#[test]
fn bootstrap_is_consistent() {
    let b = bootstrap_account("u1", "Firefox", false).unwrap();
    let dev = b.request.device.as_ref().unwrap();
    let back = b
        .device
        .unwrap_account(&dev.account_envelope, "u1", &b.device_id)
        .unwrap();
    assert_eq!(back.public(), b.account.public());
    b.request.key.verify().unwrap();
    let rk = RecoveryKey::parse(&b.recovery.to_display()).unwrap();
    assert!(
        rk.unwrap_account(b.request.recovery_envelope.as_ref().unwrap(), "u1")
            .is_ok()
    );
}

fn version(envelope: &[u8]) -> u8 {
    crate::crypto::hpke_version(envelope).unwrap()
}

#[test]
fn keys_are_sealed_to_kem_keys_where_known() {
    let alice = AccountSecret::generate();
    let bob = AccountSecret::generate();
    let carol = AccountSecret::generate();
    let dave = AccountSecret::generate();
    let mut kem = KemKeys::none();
    kem.insert_own("alice", &alice);
    kem.insert("bob", bob.pq_public().kem_public);
    // Carol has none: X25519, as before.
    let (req, mut ring) =
        new_vault(&alice, "alice", &VaultMeta::named("Home"), 1, &kem, false).unwrap();
    assert_eq!(version(&req.key_envelope.envelope), 2);
    let members = vec![
        member("alice", &alice, Role::Owner, true),
        member("bob", &bob, Role::Editor, true),
        member("carol", &carol, Role::Editor, true),
    ];
    let rot = rotate(&mut ring, &members, &VaultMeta::named("Home"), &kem).unwrap();
    let of = |id: &str| {
        &rot.envelopes
            .iter()
            .find(|e| e.user_id == id)
            .unwrap()
            .envelope
    };
    assert_eq!(
        (
            version(of("alice")),
            version(of("bob")),
            version(of("carol"))
        ),
        (2, 2, 1)
    );
    let k = keys::unwrap_vault_key(&bob, of("bob"), ring.vault_id(), 2, "bob").unwrap();
    assert_eq!(k.0, ring.get(2).unwrap().0);
    keys::unwrap_vault_key(&carol, of("carol"), ring.vault_id(), 2, "carol").unwrap();

    // Someone refused (pinned with keys, shown without): nothing is
    // sealed to them, and a failed rotation changes nothing.
    kem.refuse("carol");
    assert!(kem.refuses("carol") && !kem.has("carol"));
    assert!(matches!(
        share_envelope(&ring, &members[2].user, &kem),
        Err(EngineError::KemKeyMissing(u)) if u == "carol"
    ));
    assert!(
        missing_grants(&ring, &[member("carol", &carol, Role::Editor, false)], &kem).is_empty()
    );
    let before: Vec<u32> = ring.epochs().collect();
    let notes: Vec<(String, &VaultKeyring, ObjectMeta, Vec<PublicUser>)> = vec![];
    assert!(
        rotate_with_notes(&mut ring, &members, &VaultMeta::named("Home"), &notes, &kem).is_err()
    );
    assert_eq!(ring.epochs().collect::<Vec<_>>(), before);
    // A note's key, to a recipient refused or not.
    let (doc, _) = start_sharing(&ring, "n1", &ObjectMeta::titled("T"), b"", 0).unwrap();
    let dave_user = member("dave", &dave, Role::Viewer, false).user;
    let env = object_share_envelope(&doc, "n1", &dave_user, &kem).unwrap();
    assert_eq!(version(&env.envelope), 1);
    kem.insert("dave", dave.pq_public().kem_public);
    let env = object_share_envelope(&doc, "n1", &dave_user, &kem).unwrap();
    assert_eq!(version(&env.envelope), 2);
    kem.refuse("dave");
    assert!(object_share_envelope(&doc, "n1", &dave_user, &kem).is_err());
    assert!(
        rotate_object_key(
            &ring,
            &doc,
            "n1",
            &ObjectMeta::titled("T"),
            std::slice::from_ref(&dave_user),
            &kem
        )
        .is_err()
    );
    // The vault's key goes through, a note's recipient is refused: the
    // whole rotation fails, `ring` as it was.
    let fine = vec![
        member("alice", &alice, Role::Owner, true),
        member("bob", &bob, Role::Editor, true),
    ];
    let notes = vec![(
        "n1".to_string(),
        &doc,
        ObjectMeta::titled("T"),
        vec![dave_user],
    )];
    let before: Vec<u32> = ring.epochs().collect();
    assert!(matches!(
        rotate_with_notes(&mut ring, &fine, &VaultMeta::named("Home"), &notes, &kem),
        Err(EngineError::KemKeyMissing(u)) if u == "dave"
    ));
    assert_eq!(ring.epochs().collect::<Vec<_>>(), before);
}

#[test]
fn devices_with_kem_keys_are_approved_with_them() {
    let alice = AccountSecret::generate();
    let (old, reg) = new_device("old", false);
    assert!(old.kem.is_none() && reg.kem_public.is_none());
    let (dev, reg) = new_device("laptop", true);
    let kem = reg.kem_public.clone().unwrap();
    assert_eq!(dev.kem_public(), Some(kem.as_slice()));
    let req = approve_device(&alice, "u1", &reg.device_id, &dev.public, Some(&kem), false).unwrap();
    assert_eq!(version(&req.account_envelope), 2);
    alice
        .public()
        .verify_device_approval_v2(
            "u1",
            &reg.device_id,
            &dev.public,
            &kem,
            None,
            &req.signature,
            None,
        )
        .unwrap();
    check_approved_account(
        &dev.unwrap_account(&req.account_envelope, "u1", &reg.device_id)
            .unwrap(),
        &alice.public(),
    )
    .unwrap();
    // The code covers the KEM key: both sides compute it from what's
    // registered.
    let code = |kem: Option<&[u8]>| {
        verification_code("u1", &reg.device_id, &dev.public, kem, &alice.public()).unwrap()
    };
    assert_ne!(code(Some(&kem)), code(None));
    assert!(
        approve_device(
            &alice,
            "u1",
            &reg.device_id,
            &dev.public,
            Some(&kem[1..]),
            false
        )
        .is_err()
    );

    // An existing device's upgrade: once it has a KEM key.
    assert!(upgrade_device(&alice, "u1", "d0", &old, false).is_err());
    let mut upgraded = old.clone();
    upgraded.kem = Some(keys::DeviceKem::generate());
    let up = upgrade_device(&alice, "u1", "d0", &upgraded, false).unwrap();
    assert_eq!(up.kem_public, upgraded.kem_public().unwrap());
    alice
        .public()
        .verify_device_approval_v2(
            "u1",
            "d0",
            &old.public,
            &up.kem_public,
            None,
            &up.approval_signature,
            None,
        )
        .unwrap();
    assert!(
        upgraded
            .unwrap_account(&up.account_envelope, "u1", "d0")
            .is_ok()
    );
    assert!(
        old.unwrap_account(&up.account_envelope, "u1", "d0")
            .is_err()
    );
}

#[test]
fn new_accounts_start_with_their_keys_when_the_server_takes_them() {
    let b = bootstrap_account("u1", "browser", true).unwrap();
    let pq = b.request.pq_keys.as_ref().unwrap();
    assert_eq!(
        pq.verify(&b.account.public()).unwrap(),
        b.account.pq_public()
    );
    let first = b.request.device.as_ref().unwrap();
    let kem = first.registration.kem_public.as_ref().unwrap();
    assert_eq!(b.device.kem_public(), Some(kem.as_slice()));
    assert_eq!(version(&first.account_envelope), 2);
    b.account
        .public()
        .verify_device_approval_v2(
            "u1",
            &b.device_id,
            &b.device.public,
            kem,
            None,
            &first.approval_signature,
            None,
        )
        .unwrap();
    // Not otherwise: as before.
    let b = bootstrap_account("u1", "browser", false).unwrap();
    assert!(b.request.pq_keys.is_none() && b.device.kem.is_none());
    assert_eq!(version(&b.request.device.unwrap().account_envelope), 1);
    let (agent, req) = bootstrap_agent("a1", true);
    req.pq_keys.unwrap().verify(&agent.public()).unwrap();
    assert!(bootstrap_agent("a1", false).1.pq_keys.is_none());
}

#[test]
fn device_approvals_and_recovery_updates_carry_both_halves() {
    let alice = AccountSecret::generate();
    let public = alice.public();
    let ml_dsa = alice.pq_public().ml_dsa_public;
    let (dev, reg) = new_device("laptop", true);
    let kem = reg.kem_public.clone().unwrap();
    let check = |req: &ActivateDeviceRequest, ml_dsa: Option<&[u8]>| {
        public.verify_device_approval_v2(
            "u1",
            &reg.device_id,
            &dev.public,
            &kem,
            ml_dsa,
            &req.signature,
            req.pq_signature.as_deref(),
        )
    };
    let hybrid =
        approve_device(&alice, "u1", &reg.device_id, &dev.public, Some(&kem), true).unwrap();
    check(&hybrid, Some(&ml_dsa)).unwrap();
    check(&hybrid, None).unwrap();
    let plain =
        approve_device(&alice, "u1", &reg.device_id, &dev.public, Some(&kem), false).unwrap();
    assert!(plain.pq_signature.is_none());
    check(&plain, None).unwrap();
    // With the account's ML-DSA key, the second half is needed, and
    // must be over the same approval.
    assert!(check(&plain, Some(&ml_dsa)).is_err());
    let other = approve_device(&alice, "u1", "d9", &dev.public, Some(&kem), true).unwrap();
    let mixed = ActivateDeviceRequest {
        pq_signature: other.pq_signature,
        ..hybrid.clone()
    };
    assert!(check(&mixed, Some(&ml_dsa)).is_err());
    // Someone else's ML-DSA key doesn't check it.
    let mallory = AccountSecret::generate().pq_public().ml_dsa_public;
    assert!(check(&hybrid, Some(&mallory)).is_err());

    // A device without a KEM key, and a device's own upgrade.
    let (old, oreg) = new_device("old", false);
    let req = approve_device(&alice, "u1", &oreg.device_id, &old.public, None, true).unwrap();
    public
        .verify_device_approval(
            "u1",
            &oreg.device_id,
            &old.public,
            Some(&ml_dsa),
            &req.signature,
            req.pq_signature.as_deref(),
        )
        .unwrap();
    let mut upgraded = old.clone();
    upgraded.kem = Some(keys::DeviceKem::generate());
    let up = upgrade_device(&alice, "u1", "d0", &upgraded, true).unwrap();
    public
        .verify_device_approval_v2(
            "u1",
            "d0",
            &old.public,
            &up.kem_public,
            Some(&ml_dsa),
            &up.approval_signature,
            up.pq_signature.as_deref(),
        )
        .unwrap();

    // The first device: signed with both halves along with the keys.
    let b = bootstrap_account("u1", "browser", true).unwrap();
    let first = b.request.device.as_ref().unwrap();
    b.account
        .public()
        .verify_device_approval_v2(
            "u1",
            &b.device_id,
            &b.device.public,
            first.registration.kem_public.as_ref().unwrap(),
            Some(&b.request.pq_keys.as_ref().unwrap().ml_dsa_public),
            &first.approval_signature,
            first.pq_signature.as_deref(),
        )
        .unwrap();
    let b = bootstrap_account("u1", "browser", false).unwrap();
    assert!(b.request.device.unwrap().pq_signature.is_none());

    // A recovery update.
    let (_, update) = rotate_recovery(&alice, "u1", 7, true);
    let check = |u: &RecoveryUpdate, ml_dsa: Option<&[u8]>| {
        public.verify_recovery_update_v2(
            "u1",
            7,
            &u.recovery_envelope,
            ml_dsa,
            &u.signature,
            u.pq_signature.as_deref(),
        )
    };
    check(&update, Some(&ml_dsa)).unwrap();
    let (_, plain) = rotate_recovery(&alice, "u1", 7, false);
    assert!(plain.pq_signature.is_none());
    check(&plain, None).unwrap();
    assert!(check(&plain, Some(&ml_dsa)).is_err());
}

#[test]
fn ones_own_boxes_are_sealed_again() {
    let alice = AccountSecret::generate();
    let bob = AccountSecret::generate();
    let (req, mut ring) = new_vault(
        &alice,
        "alice",
        &VaultMeta::named("Home"),
        1,
        &KemKeys::none(),
        false,
    )
    .unwrap();
    let members = vec![
        member("alice", &alice, Role::Owner, true),
        member("bob", &bob, Role::Editor, true),
    ];
    let rot = rotate(
        &mut ring,
        &members,
        &VaultMeta::named("Home"),
        &KemKeys::none(),
    )
    .unwrap();
    let mut r = VaultKeysResponse {
        current_epoch: 2,
        envelopes: [req.key_envelope]
            .into_iter()
            .chain(rot.envelopes.into_iter().filter(|e| e.user_id == "alice"))
            .collect(),
        chain: vec![],
        objects: vec![],
        object_chain: vec![],
        shared: None,
        share_from: Default::default(),
    };
    assert!(vault_keys_to_reseal("alice", &r));
    let own = reseal_vault_keys(&alice, "alice", ring.vault_id(), &r)
        .unwrap()
        .unwrap();
    assert_eq!(
        own.envelopes.iter().map(|e| e.epoch).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(own.envelopes.iter().all(|e| version(&e.envelope) == 2));
    // As the server stores them: the keys are the same, nothing left.
    for e in &mut r.envelopes {
        e.envelope = own
            .envelopes
            .iter()
            .find(|o| o.epoch == e.epoch)
            .unwrap()
            .envelope
            .clone();
    }
    let again = keyring_from_response(&alice, "alice", ring.vault_id(), &r).unwrap();
    assert_eq!(again.get(1).unwrap().0, ring.get(1).unwrap().0);
    assert_eq!(again.get(2).unwrap().0, ring.get(2).unwrap().0);
    assert!(!vault_keys_to_reseal("alice", &r));
    assert!(
        reseal_vault_keys(&alice, "alice", ring.vault_id(), &r)
            .unwrap()
            .is_none()
    );
    // Only the boxes still sealed with X25519 are sealed again.
    r.envelopes[1].envelope = keys::wrap_vault_key(
        ring.get(2).unwrap(),
        ring.vault_id(),
        2,
        "alice",
        Recipient::X25519(&alice.public().enc_public),
    )
    .unwrap();
    let mixed = reseal_vault_keys(&alice, "alice", ring.vault_id(), &r)
        .unwrap()
        .unwrap();
    assert_eq!(
        mixed.envelopes.iter().map(|e| e.epoch).collect::<Vec<_>>(),
        vec![2]
    );
    // A box that doesn't open is an error, not something sealed again.
    r.envelopes[0].envelope = keys::wrap_vault_key(
        &VaultKey::generate(),
        "other",
        1,
        "alice",
        Recipient::X25519(&alice.public().enc_public),
    )
    .unwrap();
    assert!(reseal_vault_keys(&alice, "alice", ring.vault_id(), &r).is_err());

    // A note shared with bob: his boxes, under the note's scope.
    let (doc, _) = start_sharing(&ring, "n1", &ObjectMeta::titled("T"), b"", 0).unwrap();
    let env = object_share_envelope(&doc, "n1", &members[1].user, &KemKeys::none()).unwrap();
    let mut keys_resp = ObjectKeysResponse {
        object_id: "n1".into(),
        role: Role::Editor,
        current_epoch: env.epoch,
        envelopes: vec![env],
        chain: vec![],
        encrypted_meta: None,
        member_envelopes: vec![],
        shared: None,
        signer_proof: vec![],
    };
    assert!(note_keys_to_reseal("bob", &keys_resp));
    let own = reseal_note_keys(&bob, "bob", ring.vault_id(), &keys_resp)
        .unwrap()
        .unwrap();
    keys_resp.envelopes[0].envelope = own.envelopes[0].envelope.clone();
    assert!(!note_keys_to_reseal("bob", &keys_resp));
    let got = object_keyring_for_recipient(&bob, "bob", ring.vault_id(), &keys_resp, None).unwrap();
    assert_eq!(got.current().unwrap().1.0, doc.current().unwrap().1.0);
}
