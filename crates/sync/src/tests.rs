use notekpr_core::doc::{EntryKind, NoteDoc};
use notekpr_core::engine::{VaultMeta, VaultReplica};
use notekpr_core::keys::{VaultKey, VaultKeyring};
use notekpr_core::protocol::*;

use crate::*;

fn replica() -> VaultReplica {
    let mut ring = VaultKeyring::new("v1");
    ring.insert(1, VaultKey::generate());
    VaultReplica::new("v1", Role::Editor, ring, VaultMeta::named("Test"))
}

/// A local edit of `note`: applied to the replica's document and queued.
fn edit(r: &mut VaultReplica, note: &str, text: &str) {
    let n = r.notes.entry(note.to_string()).or_default();
    let cur = n.text();
    let u = n.set_text(&format!("{cur}{text}")).unwrap();
    r.local_change(note, u).unwrap();
}

fn ack_all(o: &mut Outbox, r: &mut VaultReplica, plan: &Plan, first_seq: i64) {
    let results: Vec<PushResult> = plan
        .ids()
        .into_iter()
        .enumerate()
        .map(|(i, id)| PushResult {
            client_update_id: id,
            seq: first_seq + i as i64,
        })
        .collect();
    o.on_ack(r, &results, true);
}

#[test]
fn unsent_updates_of_one_note_are_merged_into_one() {
    let (mut r, mut o) = (replica(), Outbox::default());
    for i in 0..50 {
        edit(&mut r, "n1", &format!("line {i}\n"));
    }
    edit(&mut r, "n2", "other");
    let plan = o.plan(&mut r, &Limits::default());
    assert_eq!(r.pending.len(), 2, "one update per note");
    assert_eq!(plan.pushes.len(), 1);
    // The merged update carries all the text.
    let n = NoteDoc::new();
    let p = r.pending.iter().find(|p| p.object_id == "n1").unwrap();
    n.apply_update(&p.update).unwrap();
    assert!(n.text().starts_with("line 0\n") && n.text().ends_with("line 49\n"));
}

#[test]
fn merging_never_undoes_a_split_paste() {
    let (mut r, mut o) = (replica(), Outbox::default());
    let limits = Limits::new(64 * 1024);
    // Parts of one big paste, each just under the edit budget.
    for _ in 0..6 {
        edit(&mut r, "n1", &"z".repeat(limits.edit_budget() - 200));
    }
    let plan = o.plan(&mut r, &limits);
    assert!(plan.held.is_empty(), "nothing became too large");
    assert_eq!(plan.ids().len(), 6);
}

#[test]
fn sent_updates_are_not_merged_or_sent_twice() {
    let (mut r, mut o) = (replica(), Outbox::default());
    edit(&mut r, "n1", "a");
    let first = o.plan(&mut r, &Limits::default());
    assert_eq!(first.ids().len(), 1);
    edit(&mut r, "n1", "b");
    let second = o.plan(&mut r, &Limits::default());
    // The first is in flight: only the new one goes out, both stay queued.
    assert_eq!(second.ids().len(), 1);
    assert_ne!(second.ids(), first.ids());
    assert_eq!(r.pending.len(), 2);
    // After a reconnect everything unacknowledged goes again, same ids.
    o.connection_reset();
    let again = o.plan(&mut r, &Limits::default());
    let mut ids = again.ids();
    ids.sort();
    let mut want = [first.ids(), second.ids()].concat();
    want.sort();
    assert_eq!(ids, want);
    ack_all(&mut o, &mut r, &again, 1);
    assert!(r.pending.is_empty());
}

#[test]
fn not_sent_updates_merge_again() {
    let (mut r, mut o) = (replica(), Outbox::default());
    edit(&mut r, "n1", "a");
    let p = o.plan(&mut r, &Limits::default());
    o.not_sent(&p.ids()); // offline: the socket was closed
    edit(&mut r, "n1", "b");
    o.plan(&mut r, &Limits::default());
    assert_eq!(r.pending.len(), 1);
}

#[test]
fn pushes_respect_count_and_byte_limits() {
    let (mut r, mut o) = (replica(), Outbox::default());
    for i in 0..30 {
        edit(&mut r, &format!("n{i}"), &"x".repeat(3000));
    }
    let limits = Limits {
        max_push_count: 4,
        ..Limits::new(10_000)
    };
    let plan = o.plan(&mut r, &limits);
    assert_eq!(plan.ids().len(), 30);
    for push in &plan.pushes {
        assert!(push.len() <= 4);
        let bytes: usize = push.iter().map(|u| u.payload.len()).sum();
        assert!(bytes <= 10_000 || push.len() == 1);
    }
}

#[test]
fn a_held_update_reaches_everyone_in_a_carrying_snapshot() {
    let (mut r, mut o) = (replica(), Outbox::default());
    r.seq = 3;
    edit(&mut r, "big", &"y".repeat(50_000));
    let limits = Limits::new(10_000);
    o.plan(&mut r, &limits);
    assert_eq!(o.carry_candidates(), vec!["big".to_string()]);
    // An ordinary snapshot waits for it; a carrying one takes it along.
    assert!(snapshot_now(&r, &o, "big", false).is_none());
    let c = carrier_now(&r, &o, "big", false, &limits).unwrap();
    assert!(c.request.carries);
    assert_eq!((c.request.covers_seq, c.held.len()), (3, 1));
    let mut other = VaultReplica::new("v1", Role::Editor, r.keyring.clone(), VaultMeta::default());
    other
        .apply_snapshot(&Snapshot {
            id: c.request.snapshot_id.clone(),
            object_id: "big".into(),
            covers_seq: 3,
            author_id: "a".into(),
            payload: c.request.payload.clone(),
            created_at: 0,
            signature: None,
        })
        .unwrap();
    assert_eq!(other.note_text("big"), "y".repeat(50_000));
    // Not when even the whole note is larger than a snapshot may be.
    let small = Limits {
        max_snapshot_bytes: 1_000,
        ..limits
    };
    assert!(carrier_now(&r, &o, "big", false, &small).is_none());
    // Once stored, the held update is done.
    o.carried(&c.held);
    assert_eq!((o.held_count(), o.unsent(&r)), (0, 0));
    assert!(o.carry_candidates().is_empty());
    assert!(carrier_now(&r, &o, "big", false, &limits).is_none());
}

#[test]
fn an_oversized_update_is_held_and_never_blocks_the_rest() {
    let (mut r, mut o) = (replica(), Outbox::default());
    edit(&mut r, "big", &"y".repeat(50_000));
    edit(&mut r, "small", "hi");
    let plan = o.plan(&mut r, &Limits::new(10_000));
    assert_eq!(plan.held.len(), 1);
    assert_eq!(plan.held[0].object_id, "big");
    assert_eq!(plan.ids().len(), 1);
    assert_eq!(o.held_count(), 1);
    assert_eq!(o.unsent(&r), 2);
    // Reported once only.
    o.connection_reset();
    assert!(o.plan(&mut r, &Limits::new(10_000)).held.is_empty());
    // The administrator raised the limit: it goes out.
    o.connection_reset();
    let later = o.plan(&mut r, &Limits::new(100_000));
    assert_eq!(later.released, 1);
    assert!(!later.ids().is_empty());
    assert_eq!(o.held_count(), 0);
}

#[test]
fn refusals_hold_drop_or_reload_one_update_each() {
    let (mut r, mut o) = (replica(), Outbox::default());
    edit(&mut r, "a", "1");
    edit(&mut r, "b", "2");
    edit(&mut r, "c", "3");
    edit(&mut r, "d", "4");
    let plan = o.plan(&mut r, &Limits::default());
    let id = |obj: &str| {
        r.pending
            .iter()
            .find(|p| p.object_id == obj)
            .unwrap()
            .client_update_id
            .clone()
    };
    let rejected = vec![
        RejectedUpdate {
            client_update_id: id("a"),
            object_id: "a".into(),
            code: REJECT_TOO_LARGE.into(),
            message: String::new(),
        },
        RejectedUpdate {
            client_update_id: id("b"),
            object_id: "b".into(),
            code: REJECT_PURGED.into(),
            message: String::new(),
        },
        RejectedUpdate {
            client_update_id: id("c"),
            object_id: "c".into(),
            code: REJECT_STALE_KEY.into(),
            message: String::new(),
        },
    ];
    let ok = PushResult {
        client_update_id: id("d"),
        seq: 1,
    };
    let reaction = o.on_rejected(&mut r, &rejected, &Limits::default());
    o.on_ack(&mut r, &[ok], true);
    assert!(reaction.reload_keys);
    assert_eq!(reaction.purged, vec!["b".to_string()]);
    assert_eq!(reaction.held.len(), 1);
    assert_eq!(o.held.len(), 1, "a is kept locally");
    let left: Vec<&str> = r.pending.iter().map(|p| p.object_id.as_str()).collect();
    assert_eq!(left, vec!["c"], "c waits for keys, b is gone, d is stored");
    // c is no longer in flight: it is planned again (with new keys); a,
    // refused as too large under these limits, stays held until they grow.
    assert_eq!(o.plan(&mut r, &Limits::default()).ids().len(), 1);
    assert_eq!(o.held_count(), 1);
    o.connection_reset();
    let bigger = Limits::new(Limits::DEFAULT_MAX_UPDATE * 2);
    assert_eq!(o.plan(&mut r, &bigger).released, 1);
    drop(plan);
}

#[test]
fn a_batch_an_older_server_refused_is_retried_one_by_one() {
    let (mut r, mut o) = (replica(), Outbox::default());
    edit(&mut r, "a", "1");
    edit(&mut r, "b", "2");
    let plan = o.plan(&mut r, &Limits::default());
    assert_eq!(plan.pushes.len(), 1);
    let reaction = o.on_batch_refused(&mut r, &plan.ids(), true, &Limits::default());
    assert!(reaction.resend);
    let next = o.plan(&mut r, &Limits::default());
    assert_eq!(next.pushes.len(), 2, "one push per update");
    // The single refused one is held, the other goes through.
    let bad = next.pushes[0][0].client_update_id.clone();
    o.on_batch_refused(&mut r, &[bad], true, &Limits::default());
    assert_eq!(o.held_count(), 1);
}

/// A comment on `note` by a fresh account, queued.
fn comment(r: &mut VaultReplica, note: &str, body: &str) {
    use notekpr_core::comments::{Action, Record, Signed};
    let me = notekpr_core::keys::AccountSecret::generate();
    let doc = r.notes.entry(note.to_string()).or_default();
    if doc.text().is_empty() {
        doc.set_text("some text");
    }
    let rec = Record::new(
        "me",
        1,
        Action::Comment {
            body: body.into(),
            anchor: notekpr_core::comments::anchor(doc, 0, doc.text().len()).unwrap(),
        },
    );
    let id = r.id.clone();
    r.local_comment(note, &Signed::sign(&me, &id, note, &rec).unwrap())
        .unwrap();
}

#[test]
fn read_only_replicas_send_only_comments() {
    let mut r = replica();
    edit(&mut r, "n1", "x");
    r.role = Role::Viewer;
    let mut o = Outbox::default();
    assert!(o.plan(&mut r, &Limits::default()).is_empty());
    comment(&mut r, "n1", "Viewers comment");
    let plan = o.plan(&mut r, &Limits::default());
    let objects: Vec<&str> = plan
        .pushes
        .iter()
        .flatten()
        .map(|u| u.object_id.as_str())
        .collect();
    assert_eq!(objects, ["c_n1"]);
}

#[test]
fn comments_are_never_merged() {
    let (mut r, mut o) = (replica(), Outbox::default());
    comment(&mut r, "n1", "One");
    comment(&mut r, "n1", "Two");
    let plan = o.plan(&mut r, &Limits::default());
    assert_eq!(plan.ids().len(), 2);
    assert_eq!(r.pending.len(), 2);
}

#[test]
fn a_rollback_requeues_the_whole_state() {
    let mut r = replica();
    r.notes.insert("n1".into(), NoteDoc::new());
    r.seq = 50;
    r.max_head_seen = 50;
    assert_eq!(recover_from_rollback(&mut r, 20), 2, "index and the note");
    assert_eq!((r.seq, r.max_head_seen), (20, 20));
    assert_eq!(r.pending.len(), 2);
}

#[test]
fn a_rollback_requeues_comments_but_shares_none() {
    let (mut r, mut o) = (replica(), Outbox::default());
    comment(&mut r, "n1", "Members only");
    comment(&mut r, "n2", "Kept");
    let plan = o.plan(&mut r, &Limits::default());
    ack_all(&mut o, &mut r, &plan, 1);
    // n1 is shared since, without its comments: they aren't sent again
    // under its key.
    let mut ring = VaultKeyring::new("v1");
    ring.insert(0x8000_0001, VaultKey::generate());
    r.doc_keys.insert("n1".into(), ring);
    r.shared.insert("n1".into());
    r.share_from.insert("n1".into(), 0x8000_0001);
    r.max_head_seen = 2;
    // index, the two notes, and the comment on n2.
    assert_eq!(recover_from_rollback(&mut r, 1), 4);
    let comments: Vec<&str> = r
        .pending
        .iter()
        .filter(|p| p.object_id.starts_with("c_"))
        .map(|p| p.object_id.as_str())
        .collect();
    assert_eq!(comments, ["c_n2"]);
}

#[test]
fn stored_copies_keep_what_cannot_be_encrypted_now() {
    let (mut r, o) = (replica(), Outbox::default());
    edit(&mut r, "n1", "x");
    let first = stored_copies(&r, &o, &[]).unwrap();
    assert_eq!(first.len(), 1);
    // The key is gone (being reloaded): the stored copy survives.
    r.keyring = VaultKeyring::new("v1");
    let kept = stored_copies(&r, &o, &first).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].payload, first[0].payload);
    assert!(
        stored_copies(&r, &o, &[]).is_none(),
        "never replace with nothing"
    );
}

#[test]
fn snapshots_wait_for_confirmation_and_catch_up() {
    let (mut r, mut o) = (replica(), Outbox::default());
    edit(&mut r, "n1", "x");
    r.seq = 3;
    assert!(
        snapshot_now(&r, &o, "n1", false).is_none(),
        "unconfirmed change"
    );
    let plan = o.plan(&mut r, &Limits::default());
    ack_all(&mut o, &mut r, &plan, 4);
    let s = snapshot_now(&r, &o, "n1", false).unwrap();
    assert_eq!(s.covers_seq, 4);
    assert!(snapshot_now(&r, &o, "missing", false).is_none());
    r.seq = 0;
    assert!(snapshot_now(&r, &o, "n1", false).is_none(), "not caught up");
}

/// Someone a single note is shared with doesn't know the vault's sequence
/// numbers: what they store covers none of the log, once the note has
/// caught up — a revision as well as a snapshot carrying a held update.
#[test]
fn snapshots_of_a_note_shared_with_us_cover_none_of_the_log() {
    let mut r = VaultReplica::for_shared_notes("v1");
    r.role = Role::Editor;
    let mut ring = VaultKeyring::new("v1");
    ring.insert(notekpr_core::keys::FIRST_DOC_EPOCH, VaultKey::generate());
    r.doc_keys.insert("n".into(), ring);
    r.seq = 7;
    let mut o = Outbox::default();
    edit(&mut r, "n", "hello");
    let plan = o.plan(&mut r, &Limits::default());
    ack_all(&mut o, &mut r, &plan, 3);
    assert!(snapshot_now(&r, &o, "n", false).is_none(), "not caught up");
    assert_eq!(snapshot_now(&r, &o, "n", true).unwrap().covers_seq, 0);
    let limits = Limits::new(10_000);
    edit(&mut r, "n", &"y".repeat(50_000));
    o.plan(&mut r, &limits);
    assert!(carrier_now(&r, &o, "n", false, &limits).is_none());
    let c = carrier_now(&r, &o, "n", true, &limits).unwrap();
    assert_eq!((c.request.covers_seq, c.request.carries), (0, true));
}

#[test]
fn a_new_note_waits_for_its_key_then_goes_out_under_it() {
    let (mut r, mut o) = (replica(), keyed());
    assert!(o.new_document_key(&mut r, "n1", "Trip"));
    assert!(!o.new_document_key(&mut r, "n1", "Trip"), "only once");
    edit(&mut r, "n1", "pack");
    edit(&mut r, "n2", "other");
    let plan = o.plan(&mut r, &Limits::default());
    assert_eq!(plan.register.len(), 1);
    assert_eq!(plan.register[0].object_id, "n1");
    assert!(plan.register[0].update.private);
    let objects: Vec<String> = plan
        .pushes
        .iter()
        .flatten()
        .map(|u| u.object_id.clone())
        .collect();
    assert_eq!(objects, vec!["n2".to_string()], "n1 waits for its key");
    assert!(snapshot_now(&r, &o, "n1", false).is_none());
    o.key_registered("n1");
    let plan = o.plan(&mut r, &Limits::default());
    assert!(plan.register.is_empty());
    let u = &plan.pushes[0][0];
    assert_eq!(u.object_id, "n1");
    let epoch = notekpr_core::crypto::sym_epoch(&u.payload).unwrap();
    assert!(
        notekpr_core::keys::is_doc_epoch(epoch),
        "never under the vault key"
    );
}

#[test]
fn a_refused_key_falls_back_to_the_vault_key() {
    let (mut r, mut o) = (replica(), keyed());
    o.new_document_key(&mut r, "n1", "Trip");
    edit(&mut r, "n1", "pack");
    o.key_refused(&mut r, "n1");
    let plan = o.plan(&mut r, &Limits::default());
    let u = &plan.pushes[0][0];
    let epoch = notekpr_core::crypto::sym_epoch(&u.payload).unwrap();
    assert!(!notekpr_core::keys::is_doc_epoch(epoch));
}

#[test]
fn unregistered_keys_survive_a_reload() {
    let (mut r, mut o) = (replica(), keyed());
    o.new_document_key(&mut r, "n1", "Trip");
    let stored = serde_json_roundtrip(&o);
    let mut fresh = replica();
    fresh.keyring = r.keyring.clone();
    let mut o2 = stored;
    o2.restore_new_keys(&mut fresh);
    assert_eq!(
        fresh.doc_keys["n1"].current().unwrap().1.0,
        r.doc_keys["n1"].current().unwrap().1.0
    );
    assert_eq!(o2.new_keys.len(), 1);
}

#[test]
fn a_reload_recognises_keys_the_server_already_has() {
    let (mut r, mut o) = (replica(), keyed());
    o.new_document_key(&mut r, "n1", "Trip");
    o.new_document_key(&mut r, "n2", "Other");
    let ring = r.doc_keys["n1"].clone();
    // The server answered n1's registration but the answer was lost; the
    // client reloads its keys from the server.
    r.doc_keys.clear();
    r.doc_keys.insert("n1".into(), ring);
    o.keys_reloaded(&mut r, true);
    let waiting: Vec<&str> = o.new_keys.iter().map(|k| k.object_id.as_str()).collect();
    assert_eq!(waiting, vec!["n2"]);
    assert!(r.doc_keys.contains_key("n2"), "n2's key put back");
}

#[test]
fn a_key_wrapped_under_an_old_vault_key_is_replaced() {
    let (mut r, mut o) = (replica(), keyed());
    r.index.create("n1", "Trip.md", EntryKind::Note, 1);
    o.new_document_key(&mut r, "n1", "Trip");
    let old = r.doc_keys["n1"].current().unwrap().1.0;
    let next = VaultKey::generate();
    r.keyring.insert(2, next);
    o.key_refused(&mut r, "n1");
    assert_eq!(o.new_keys.len(), 1);
    let env = &o.new_keys[0].update.vault_envelope;
    assert_eq!(notekpr_core::crypto::sym_epoch(env).unwrap(), 2);
    assert_ne!(r.doc_keys["n1"].current().unwrap().1.0, old);
    // Refused again under the current key: it stays under the vault key.
    o.key_refused(&mut r, "n1");
    assert!(o.new_keys.is_empty() && !r.doc_keys.contains_key("n1"));
}

#[test]
fn servers_without_note_keys_get_none() {
    let (mut r, mut o) = (replica(), Outbox::default());
    assert!(!o.new_document_key(&mut r, "n1", "Trip"));
    edit(&mut r, "old", "text");
    let plan = o.plan(&mut r, &Limits::default());
    ack_all(&mut o, &mut r, &plan, 1);
    assert!(matches!(
        snapshot_action(&r, &o, "old", false),
        Some(SnapshotAction::Snapshot(_))
    ));
}

fn keyed() -> Outbox {
    let mut o = Outbox::default();
    o.note_keys = true;
    o
}

fn serde_json_roundtrip(o: &Outbox) -> Outbox {
    let v = serde_json::to_vec(o).unwrap();
    serde_json::from_slice(&v).unwrap()
}

#[test]
fn an_older_note_gets_its_own_key_at_its_next_snapshot() {
    let (mut r, mut o) = (replica(), keyed());
    edit(&mut r, "old", "under the vault key");
    let plan = o.plan(&mut r, &Limits::default());
    ack_all(&mut o, &mut r, &plan, 1);
    match snapshot_action(&r, &o, "old", false).unwrap() {
        SnapshotAction::AdoptKey { update, .. } => {
            assert!(update.private && update.snapshot.is_some());
        }
        SnapshotAction::Snapshot(_) => panic!("should move to its own key"),
    }
    match snapshot_action(&r, &o, INDEX_OBJECT_ID, false) {
        Some(SnapshotAction::Snapshot(_)) => {}
        _ => panic!("the index stays under the vault key"),
    }
}

#[test]
fn a_new_quick_note_without_room_waits_with_its_key() {
    let (mut r, mut o) = (replica(), keyed());
    o.new_document_key(&mut r, "n1", "2026-10-25 09.15");
    edit(&mut r, "n1", "call the plumber");
    let plan = o.plan(&mut r, &Limits::default());
    assert_eq!(plan.register.len(), 1);
    // The server is full: the key stays, unregistered, and isn't sent again.
    o.key_without_room("n1");
    assert!(o.waits_for_room("n1"));
    let plan = o.plan(&mut r, &Limits::default());
    assert!(plan.register.is_empty() && plan.pushes.is_empty());
    assert!(o.unconfirmed(&r, "n1"), "the note is kept");
    // Room again: the key goes out, then the text under it.
    o.room_freed(&mut r);
    assert!(!o.waits_for_room("n1"));
    let plan = o.plan(&mut r, &Limits::default());
    assert_eq!(plan.register.len(), 1);
    o.key_registered("n1");
    let plan = o.plan(&mut r, &Limits::default());
    assert_eq!(plan.ids().len(), 1);
    // A new connection tries again as well.
    o.new_document_key(&mut r, "n2", "Later");
    o.key_without_room("n2");
    o.connection_reset();
    assert_eq!(o.plan(&mut r, &Limits::default()).register.len(), 1);
}

#[test]
fn updates_refused_for_full_quick_notes_wait_for_room() {
    let (mut r, mut o) = (replica(), Outbox::default());
    edit(&mut r, "n1", "first");
    edit(&mut r, "old", "edit");
    let plan = o.plan(&mut r, &Limits::default());
    let id = |r: &VaultReplica, obj: &str| {
        r.pending
            .iter()
            .find(|p| p.object_id == obj)
            .unwrap()
            .client_update_id
            .clone()
    };
    let (n1, old) = (id(&r, "n1"), id(&r, "old"));
    // A later edit of the new note, not sent yet.
    edit(&mut r, "n1", " and more");
    let reaction = o.on_rejected(
        &mut r,
        &[RejectedUpdate {
            client_update_id: n1.clone(),
            object_id: "n1".into(),
            code: REJECT_QUICK_NOTES_FULL.into(),
            message: "full".into(),
        }],
        &Limits::default(),
    );
    o.on_ack(
        &mut r,
        &[PushResult {
            client_update_id: old,
            seq: 1,
        }],
        true,
    );
    assert_eq!(reaction.held.len(), 1, "told once");
    assert_eq!(reaction.held[0].reason, HoldReason::NoRoom);
    assert!(o.waits_for_room("n1"));
    assert_eq!(o.held_count(), 2, "the note's later edit waits with it");
    assert!(r.pending.is_empty());
    // So do edits made while it waits: not sent, not told about again.
    edit(&mut r, "n1", " and later");
    let waiting = o.plan(&mut r, &Limits::default());
    assert!(waiting.pushes.is_empty() && waiting.held.is_empty());
    assert_eq!(o.held_count(), 3);
    // A larger size limit doesn't release them, room does.
    o.connection_reset();
    let bigger = Limits::new(Limits::DEFAULT_MAX_UPDATE * 2);
    let plan2 = o.plan(&mut r, &bigger);
    assert_eq!(plan2.released, 0);
    assert!(plan2.pushes.is_empty());
    assert_eq!(o.room_freed(&mut r), 3);
    // The refused one keeps its id (it was sent once); the later ones merge.
    assert_eq!(o.plan(&mut r, &Limits::default()).ids().len(), 2);
    assert_eq!(o.held_count(), 0);
    drop(plan);
}

/// What creates an object on the server says whether it is a drawing (the
/// vault's index tells); drawings without room wait like quick notes.
#[test]
fn drawings_say_so_and_wait_for_room() {
    let (mut r, mut o) = (replica(), keyed());
    // As the apps make one: its key may come before its index entry.
    assert!(o.new_document_key(&mut r, "d", "Sketch"));
    r.index.create("d", "Sketch.drawing", EntryKind::Drawing, 1);
    let u = r
        .notes
        .entry("d".into())
        .or_default()
        .set_text("x")
        .unwrap();
    r.local_change("d", u).unwrap();
    o.new_document_key(&mut r, "n", "Note");
    r.index.create("n", "Note.md", EntryKind::Note, 1);
    edit(&mut r, "n", "text");
    let plan = o.plan(&mut r, &Limits::default());
    let key = |id: &str| plan.register.iter().find(|k| k.object_id == id).unwrap();
    assert_eq!(key("d").update.kind, ObjectKind::Drawing);
    assert_eq!(key("n").update.kind, ObjectKind::Note);

    // No room for it: the key waits, as the drawing's content.
    o.key_without_room("d");
    o.key_registered("n");
    let plan = o.plan(&mut r, &Limits::default());
    assert!(plan.register.is_empty());
    let ids = plan.ids();
    assert_eq!(ids.len(), 1);
    assert!(o.waits_for_room("d"));
    // Registered after all, its pushes say what it is; refused for want of
    // room, it waits like a quick note.
    o.room_freed(&mut r);
    o.key_registered("d");
    o.connection_reset();
    let plan = o.plan(&mut r, &Limits::default());
    let push = plan.pushes.concat();
    let d = push.iter().find(|u| u.object_id == "d").unwrap();
    assert_eq!(d.kind, ObjectKind::Drawing);
    assert!(
        push.iter()
            .filter(|u| u.object_id != "d")
            .all(|u| u.kind == ObjectKind::Note)
    );
    let reaction = o.on_rejected(
        &mut r,
        &[RejectedUpdate {
            client_update_id: d.client_update_id.clone(),
            object_id: "d".into(),
            code: REJECT_DRAWINGS_FULL.into(),
            message: "full".into(),
        }],
        &Limits::default(),
    );
    assert_eq!(reaction.held[0].reason, HoldReason::NoRoom);
    assert!(o.waits_for_room("d"));
    assert_eq!(o.room_freed(&mut r), 1);
}

mod invitations {
    use super::*;
    use crate::members::{self, Completion, MemberLog, NotCompleted};
    use notekpr_core::invitation::{Invitee, NotAdded};
    use notekpr_core::keys::AccountSecret;

    /// One's own invitations from before get their second half only if
    /// made before one's apps first saw hybrid signatures, never if after
    /// the fixed day, whatever the settings (which a server can hide) say,
    /// and only while still fresh: none from 2027-05-30 (#79).
    #[test]
    fn the_backfill_ends_on_a_fixed_day() {
        use members::{BACKFILL_UNTIL, backfills};
        use notekpr_core::invitation::MAX_AGE_MS;
        let day = 24 * 3600 * 1000;
        let seen = BACKFILL_UNTIL - 30 * day;
        let now = seen + day;
        assert!(backfills(seen, now, seen - 1));
        assert!(!backfills(seen, now, seen), "made since: not ours");
        assert!(!backfills(0, now, seen - 1), "no app saw them: nothing");
        assert!(!backfills(seen, now, now - MAX_AGE_MS - 1), "too old");
        assert!(!backfills(seen, now, i64::MIN), "from the dawn of time");
        // Settings saying "first" is later can't move the fixed day.
        let later = BACKFILL_UNTIL + 10 * day;
        assert!(backfills(later, later, BACKFILL_UNTIL - 1));
        assert!(!backfills(later, later, BACKFILL_UNTIL));
        // From 2027-05-30, nothing at all.
        let end = BACKFILL_UNTIL + MAX_AGE_MS;
        assert_eq!(end, 1_811_635_200_000, "2027-05-30");
        for created_at in [i64::MIN, 0, BACKFILL_UNTIL - 1] {
            assert!(!backfills(i64::MAX, end + 1, created_at));
        }
    }

    fn public(id: &str, a: &AccountSecret) -> PublicUser {
        PublicUser {
            id: id.into(),
            display_name: id.into(),
            email: None,
            kind: PrincipalKind::Human,
            account_key: Some(PublicAccountKey::new(
                id,
                1,
                &a.public(),
                &a.sign_account_key(id, 1),
            )),
        }
    }

    type Setup = (
        AccountSecret,
        AccountSecret,
        VaultKeyring,
        MemberLog,
        SentInvitation,
    );

    /// Alice's new vault, its log verified; an invitation to Bob by
    /// address, accepted by him as his app does.
    fn setup(object: Option<&str>) -> Setup {
        setup_with(object, false)
    }

    /// [`setup`], with both halves everywhere when `hybrid` (#79): Alice's
    /// keys in the log, the invitation's and the acceptance's second halves.
    fn setup_with(object: Option<&str>, hybrid: bool) -> Setup {
        let (alice, bob) = (AccountSecret::generate(), AccountSecret::generate());
        let (req, ring) = notekpr_core::engine::new_vault(
            &alice,
            "alice",
            &notekpr_core::engine::VaultMeta::named("Family"),
            1,
            &notekpr_core::engine::KemKeys::none(),
            hybrid,
        )
        .unwrap();
        let entries = vec![req.log_entry.unwrap(), req.signed_from_start.unwrap()];
        let log = MemberLog::verify(&req.id, &alice.public(), entries, None).unwrap();
        let sent = members::invitation(
            &alice,
            "alice",
            &req.id,
            object,
            Invitee::Email(" Bob@Example.com"),
            Role::Editor,
            object.is_some(),
            notekpr_core::now_ms(),
            hybrid,
        )
        .unwrap();
        assert_eq!(sent.email.as_deref(), Some("bob@example.com"));
        // What Bob sees, and accepts.
        let received = ReceivedInvitation {
            id: sent.id.clone(),
            vault_id: req.id.clone(),
            object_id: sent.object_id.clone(),
            from: public("alice", &alice),
            user_id: None,
            email: sent.email.clone(),
            role: sent.role.clone(),
            created_at: sent.created_at,
            expires_at: sent.created_at + 1000,
            signature: sent.signature.clone(),
            accepted: false,
            with_comments: sent.with_comments,
            pq_signature: sent.pq_signature.clone(),
            acceptance_pq: false,
        };
        // A pinned key other than the inviter's: not offered.
        let other = AccountSecret::generate().public().fingerprint();
        assert!(members::acceptance(&bob, "bob", &received, Some(&other), None, hybrid).is_none());
        let (signature, pq_signature) =
            members::acceptance(&bob, "bob", &received, None, None, hybrid).unwrap();
        let inv = SentInvitation {
            id: sent.id,
            vault_id: req.id.clone(),
            object_id: sent.object_id,
            user: None,
            email: sent.email,
            role: sent.role,
            invited_by: "alice".into(),
            created_at: sent.created_at,
            expires_at: sent.created_at + 1000,
            signature: sent.signature,
            accepted: Some(InvitationAcceptance {
                user: public("bob", &bob),
                accepted_at: sent.created_at,
                signature,
                pq_signature,
            }),
            with_comments: sent.with_comments,
            pq_signature: sent.pq_signature,
        };
        (alice, bob, ring, log, inv)
    }

    #[test]
    fn an_owners_app_adds_whoever_accepted_with_the_vault_key_and_a_log_entry() {
        let (alice, bob, ring, log, inv) = setup(None);
        let now = notekpr_core::now_ms();
        let (done, user, key) = members::completion(
            &log,
            &alice,
            "alice",
            &ring,
            None,
            &inv,
            None,
            &notekpr_core::engine::KemKeys::none(),
            false,
            now,
        )
        .unwrap();
        assert_eq!(user.id, "bob");
        assert_eq!(key, bob.public());
        let Completion::Member(req) = done else {
            panic!("a member")
        };
        assert_eq!(req.invitation_id.as_deref(), Some(inv.id.as_str()));
        assert_eq!(req.role, Role::Editor);
        // Bob can open the vault key; the entry continues the log, adding
        // him with that key.
        let env = req.key_envelope.unwrap();
        let k = notekpr_core::keys::unwrap_vault_key(&bob, &env.envelope, &inv.vault_id, 1, "bob")
            .unwrap();
        assert_eq!(k.0, ring.get(1).unwrap().0);
        let mut entries = log.entries.clone();
        entries.push(req.log_entry.unwrap());
        let after = MemberLog::verify(&inv.vault_id, &alice.public(), entries, None).unwrap();
        assert!(
            after
                .state
                .unwrap()
                .vouches_for("bob", Role::Editor, &bob.public())
        );

        // Pinned differently: the owner compares fingerprints first.
        let other = AccountSecret::generate().public().fingerprint();
        assert_eq!(
            members::completion(
                &log,
                &alice,
                "alice",
                &ring,
                None,
                &inv,
                Some(&other),
                &notekpr_core::engine::KemKeys::none(),
                false,
                now
            )
            .unwrap_err(),
            NotCompleted::Refused(NotAdded::KeyChanged)
        );
        // No log: nothing.
        assert_eq!(
            members::completion(
                &MemberLog::default(),
                &alice,
                "alice",
                &ring,
                None,
                &inv,
                None,
                &notekpr_core::engine::KemKeys::none(),
                false,
                now
            )
            .unwrap_err(),
            NotCompleted::NoLog
        );
    }

    /// Where the log has their post-quantum keys (a note shared with them
    /// before), the vault key is sealed to those and the entry lists them:
    /// with the server hiding their keys, or showing others, nobody is
    /// added — never with X25519 alone, never to keys other than listed.
    #[test]
    fn whoever_the_log_has_keys_for_is_added_only_with_those() {
        use notekpr_core::engine::KemKeys;
        use notekpr_core::memberlog::{LogBody, LogMember};
        let (alice, bob, ring, mut log, inv) = setup_with(None, true);
        let share = log
            .next(
                &alice,
                "alice",
                &inv.vault_id,
                LogBody::Share {
                    object_id: "n1".into(),
                    member: LogMember::new("bob", Role::Viewer, &bob.public())
                        .with_pq(Some(bob.pq_public())),
                },
                2,
            )
            .unwrap();
        log.accept(share).unwrap();
        let now = notekpr_core::now_ms();
        let complete = |kem: &KemKeys| {
            members::completion(
                &log, &alice, "alice", &ring, None, &inv, None, kem, true, now,
            )
        };
        assert_eq!(
            complete(&KemKeys::none()).unwrap_err(),
            NotCompleted::NoPqKeys
        );
        // Others: their acceptance doesn't check out with them, nor would
        // they be the ones listed.
        let mut others = KemKeys::none();
        others.insert_pq("bob", AccountSecret::generate().pq_public());
        assert!(complete(&others).is_err());
        let mut theirs = KemKeys::none();
        theirs.insert_pq("bob", bob.pq_public());
        let (done, ..) = complete(&theirs).unwrap();
        let Completion::Member(req) = done else {
            panic!("a member")
        };
        let env = req.key_envelope.unwrap();
        assert_eq!(notekpr_core::crypto::hpke_version(&env.envelope), Ok(2));
        match req.log_entry.unwrap().body {
            LogBody::Add { member } => assert_eq!(member.pq, Some(bob.pq_public())),
            other => panic!("expected add, got {other:?}"),
        }
    }

    /// A log with post-quantum keys gets no entry for a server that doesn't
    /// take hybrid signatures (rolled back to an older release): it would
    /// store it without its second half, and the log would never verify
    /// again. One without them goes on as before.
    #[test]
    fn a_log_with_keys_gets_nothing_for_a_server_without_hybrid_signatures() {
        use notekpr_core::engine::KemKeys;
        let (_, _, _, old, _) = setup(None);
        assert!(!old.has_pq() && old.sendable(false));
        let (alice, bob, ring, log, inv) = setup_with(None, true);
        assert!(log.has_pq());
        assert!(!log.sendable(false) && log.sendable(true));
        let mut theirs = KemKeys::none();
        theirs.insert_pq("bob", bob.pq_public());
        let now = notekpr_core::now_ms();
        let complete = |hybrid| {
            members::completion(
                &log, &alice, "alice", &ring, None, &inv, None, &theirs, hybrid, now,
            )
        };
        assert_eq!(complete(false).unwrap_err(), NotCompleted::NoPqKeys);
        assert!(complete(true).is_ok());
    }

    /// With both halves (#79): whoever accepted is added with their keys,
    /// the invitation and the acceptance checked whole; an acceptance from
    /// before, without its second half, waits for it.
    #[test]
    fn an_invitation_with_both_halves_is_completed_with_the_persons_keys() {
        use notekpr_core::engine::KemKeys;
        use notekpr_core::memberlog::LogBody;
        let (alice, bob, ring, log, inv) = setup_with(None, true);
        assert!(inv.pq_signature.is_some());
        assert!(inv.accepted.as_ref().unwrap().pq_signature.is_some());
        let mut kem = KemKeys::none();
        kem.insert_pq("bob", bob.pq_public());
        let now = notekpr_core::now_ms();
        let complete = |inv: &SentInvitation| {
            members::completion(
                &log, &alice, "alice", &ring, None, inv, None, &kem, true, now,
            )
        };
        let (done, ..) = complete(&inv).unwrap();
        let Completion::Member(req) = done else {
            panic!("a member")
        };
        let entry = req.log_entry.unwrap();
        assert!(entry.pq_signature.is_some());
        match entry.body {
            LogBody::Add { member } => assert_eq!(member.pq, Some(bob.pq_public())),
            other => panic!("expected add, got {other:?}"),
        }
        let mut before = inv.clone();
        before.accepted.as_mut().unwrap().pq_signature = None;
        assert_eq!(
            complete(&before).unwrap_err(),
            NotCompleted::Refused(NotAdded::BadAcceptance)
        );
        // Its second half added (`acceptance_pq_signature`): completed.
        let received = ReceivedInvitation {
            id: inv.id.clone(),
            vault_id: inv.vault_id.clone(),
            object_id: None,
            from: public("alice", &alice),
            user_id: None,
            email: inv.email.clone(),
            role: inv.role.clone(),
            created_at: inv.created_at,
            expires_at: inv.expires_at,
            signature: inv.signature.clone(),
            accepted: true,
            with_comments: false,
            pq_signature: inv.pq_signature.clone(),
            acceptance_pq: false,
        };
        before.accepted.as_mut().unwrap().pq_signature =
            members::acceptance_pq_signature(&bob, "bob", &received);
        assert!(complete(&before).is_ok());
        // And an invitation from before, without its second half: once its
        // inviter's app adds it.
        let mut old = inv.clone();
        old.pq_signature = None;
        assert_eq!(
            complete(&old).unwrap_err(),
            NotCompleted::Refused(NotAdded::BadSignature)
        );
        old.pq_signature = members::invitation_pq_signature(&alice, &old);
        assert!(complete(&old).is_ok());
    }

    #[test]
    fn a_note_goes_with_its_own_key_signed_for_them() {
        let (alice, bob, ring, log, inv) = setup(Some("n1"));
        let mut note = VaultKeyring::new(&inv.vault_id);
        note.insert(notekpr_core::keys::FIRST_DOC_EPOCH, VaultKey::generate());
        let now = notekpr_core::now_ms();
        assert_eq!(
            members::completion(
                &log,
                &alice,
                "alice",
                &ring,
                None,
                &inv,
                None,
                &notekpr_core::engine::KemKeys::none(),
                false,
                now
            )
            .unwrap_err(),
            NotCompleted::NoNoteKey
        );
        let (done, ..) = members::completion(
            &log,
            &alice,
            "alice",
            &ring,
            Some(&note),
            &inv,
            None,
            &notekpr_core::engine::KemKeys::none(),
            false,
            now,
        )
        .unwrap();
        let Completion::Share {
            object_id,
            req,
            with_comments,
        } = done
        else {
            panic!("a note")
        };
        assert_eq!(object_id, "n1");
        assert!(with_comments, "as the owner signed it");
        let (epoch, key) = note.current().unwrap();
        assert!(notekpr_core::memberlog::verify_note_grant(
            &alice.public(),
            None,
            &inv.vault_id,
            "n1",
            "bob",
            epoch,
            key,
            req.envelope.signature.as_deref().unwrap(),
            None,
        ));
        let mut entries = log.entries.clone();
        entries.push(req.log_entry.unwrap());
        let after = MemberLog::verify(&inv.vault_id, &alice.public(), entries, None).unwrap();
        assert!(
            after
                .state
                .unwrap()
                .shares
                .contains_key(&("n1".into(), "bob".into()))
        );
        let _ = bob;
    }
}

mod pq_keys {
    use std::collections::BTreeMap;

    use notekpr_core::engine::{self, KemKeys};
    use notekpr_core::keys::{self, AccountSecret};
    use notekpr_core::protocol::{AccountPqKeys, PrincipalKind, PublicAccountKey, PublicUser};

    use crate::pq::{self, KemWithdrawn, PqStatus, Refusal};

    #[test]
    fn keys_are_pinned_then_held_to() {
        let bob = AccountSecret::generate();
        let account = bob.public();
        let theirs = AccountPqKeys::new("bob", bob.sign_pq_keys("bob"));
        let mut pins = BTreeMap::new();
        // None yet: as before.
        assert_eq!(pq::check(&mut pins, "bob", &account, None), PqStatus::None);
        assert!(pins.is_empty());
        // First seen: checked and pinned; then as pinned.
        assert_eq!(
            pq::check(&mut pins, "bob", &account, Some(&theirs)),
            PqStatus::New(bob.pq_public())
        );
        assert_eq!(pins["bob"], bob.pq_public().pin());
        let again = AccountPqKeys::new("bob", bob.sign_pq_keys("bob"));
        assert_eq!(
            pq::check(&mut pins, "bob", &account, Some(&again)),
            PqStatus::Match(bob.pq_public())
        );
        // Shown without them now: refused, not X25519.
        assert_eq!(
            pq::check(&mut pins, "bob", &account, None),
            PqStatus::Refused(Refusal::Missing)
        );
        // Others, though vouched for by his account key: refused.
        let mallory = AccountSecret::generate();
        let mut others = mallory.sign_pq_keys("bob");
        others.ml_dsa_by_ed25519 = bob
            .sign(&keys::ml_dsa_key_statement(
                "bob",
                &others.keys.ml_dsa_public,
            ))
            .to_vec();
        others.kem_by_ed25519 = bob
            .sign(&keys::account_kem_statement(
                "bob",
                notekpr_core::crypto::KEM_SUITE,
                &others.keys.kem_public,
            ))
            .to_vec();
        let others = AccountPqKeys::new("bob", others);
        assert_eq!(
            pq::check(&mut pins, "bob", &account, Some(&others)),
            PqStatus::Refused(Refusal::Changed)
        );
        assert_eq!(pins["bob"], bob.pq_public().pin(), "the pin stays");
        // Keys that don't verify with his account key, or are someone
        // else's: refused, pinned or not.
        let mut fresh = BTreeMap::new();
        let forged = AccountPqKeys::new("bob", mallory.sign_pq_keys("bob"));
        assert_eq!(
            pq::check(&mut fresh, "bob", &account, Some(&forged)),
            PqStatus::Refused(Refusal::Invalid)
        );
        assert_eq!(
            pq::check(&mut fresh, "carol", &account, Some(&theirs)),
            PqStatus::Refused(Refusal::Invalid)
        );
        assert!(fresh.is_empty());
    }

    #[test]
    fn keys_are_sealed_to_whom_they_check_out_for() {
        let alice = AccountSecret::generate();
        let bob = AccountSecret::generate();
        let carol = AccountSecret::generate();
        let dave = AccountSecret::generate();
        let shown_bob = AccountPqKeys::new("bob", bob.sign_pq_keys("bob"));
        let mut pins = BTreeMap::new();
        // Dave was pinned with keys before; now the server hides them.
        pins.insert("dave".to_string(), dave.pq_public().pin());
        let (bp, cp, dp) = (bob.public(), carol.public(), dave.public());
        let (kem, refused) = pq::kem_keys(
            &mut pins,
            [
                ("bob", &bp, Some(&shown_bob), None),
                ("carol", &cp, None, None),
                ("dave", &dp, None, None),
            ],
        );
        assert!(kem.has("bob") && !kem.has("carol"));
        assert!(kem.refuses("dave"));
        assert_eq!(refused, vec![("dave".to_string(), Refusal::Missing)]);
        // Someone pinned whom the app leaves out of the check is refused
        // too, never sealed to with X25519.
        let (left_out, _) = pq::kem_keys(&mut pins, [("carol", &cp, None, None)]);
        assert!(left_out.refuses("bob") && left_out.refuses("dave"));
        assert!(!left_out.refuses("carol"));

        let (_, ring) = engine::new_vault(
            &alice,
            "alice",
            &engine::VaultMeta::named("V"),
            1,
            &KemKeys::none(),
            false,
        )
        .unwrap();
        let user = |id: &str, a: &AccountSecret| notekpr_core::protocol::PublicUser {
            id: id.into(),
            display_name: id.into(),
            email: None,
            kind: notekpr_core::protocol::PrincipalKind::Human,
            account_key: Some(notekpr_core::protocol::PublicAccountKey::new(
                id,
                1,
                &a.public(),
                &a.sign_account_key(id, 1),
            )),
        };
        let v = |e: &[u8]| notekpr_core::crypto::hpke_version(e).unwrap();
        let to_bob = engine::share_envelope(&ring, &user("bob", &bob), &kem).unwrap();
        assert_eq!(v(&to_bob.envelope), 2);
        let to_carol = engine::share_envelope(&ring, &user("carol", &carol), &kem).unwrap();
        assert_eq!(v(&to_carol.envelope), 1);
        assert!(engine::share_envelope(&ring, &user("dave", &dave), &kem).is_err());
    }

    #[test]
    fn a_server_that_stops_listing_the_suite_is_refused() {
        let mut seen = false;
        assert_eq!(pq::server_takes_kem(&mut seen, false), Ok(false));
        assert!(!seen);
        assert_eq!(pq::server_takes_kem(&mut seen, true), Ok(true));
        assert!(seen);
        assert_eq!(pq::server_takes_kem(&mut seen, false), Err(KemWithdrawn));
        assert!(seen, "never unset");
        assert_eq!(pq::server_takes_kem(&mut seen, true), Ok(true));
    }

    #[test]
    fn a_server_that_stops_listing_hybrid_signatures_is_refused() {
        let mut seen = false;
        assert_eq!(pq::server_takes_hybrid(&mut seen, false), Ok(false));
        assert_eq!(pq::server_takes_hybrid(&mut seen, true), Ok(true));
        assert_eq!(
            pq::server_takes_hybrid(&mut seen, false),
            Err(pq::HybridWithdrawn)
        );
        assert!(seen, "never unset");
    }

    /// Where the log has someone's keys, keys are sealed to those, and the
    /// server must show the same: it can't hide them from an app that
    /// never saw them, nor show others.
    #[test]
    fn sealing_follows_the_log() {
        let bob = AccountSecret::generate();
        let account = bob.public();
        let logged = bob.pq_public();
        let theirs = AccountPqKeys::new("bob", bob.sign_pq_keys("bob"));
        let mut pins = BTreeMap::new();
        // No pin yet, the server hides them: refused (without the log, X25519).
        assert_eq!(
            pq::check_with_log(&mut pins, "bob", &account, None, Some(&logged)),
            PqStatus::Refused(Refusal::Missing)
        );
        assert_eq!(
            pq::check_with_log(&mut pins, "bob", &account, None, None),
            PqStatus::None
        );
        // Others than the log's, though signed by his account key: refused.
        let mallory = AccountSecret::generate();
        let mut others = mallory.sign_pq_keys("bob");
        others.ml_dsa_by_ed25519 = bob
            .sign(&keys::ml_dsa_key_statement(
                "bob",
                &others.keys.ml_dsa_public,
            ))
            .to_vec();
        others.kem_by_ed25519 = bob
            .sign(&keys::account_kem_statement(
                "bob",
                notekpr_core::crypto::KEM_SUITE,
                &others.keys.kem_public,
            ))
            .to_vec();
        let others = AccountPqKeys::new("bob", others);
        assert_eq!(
            pq::check_with_log(&mut pins, "bob", &account, Some(&others), Some(&logged)),
            PqStatus::Refused(Refusal::Changed)
        );
        assert!(pins.is_empty());
        // The same: used, and pinned.
        assert_eq!(
            pq::check_with_log(&mut pins, "bob", &account, Some(&theirs), Some(&logged)),
            PqStatus::New(logged.clone())
        );
        let (kem, refused) =
            pq::kem_keys(&mut pins, [("bob", &account, Some(&theirs), Some(&logged))]);
        assert!(kem.has("bob") && refused.is_empty());
    }

    /// An owner's app writes down its own keys first, then everyone else's
    /// the log lacks, as the server shows them and checked; and the log
    /// then has it sign with both halves.
    #[test]
    fn an_owner_writes_down_everyones_keys_its_own_first() {
        use crate::members::MemberLog;
        use notekpr_core::memberlog::{LogBody, LogEntry, LogMember, key_commitment};
        use notekpr_core::protocol::Role;
        let (alice, bob, rita, eve) = (
            AccountSecret::generate(),
            AccountSecret::generate(),
            AccountSecret::generate(),
            AccountSecret::generate(),
        );
        let first = LogEntry::sign(
            &alice,
            "alice",
            "v",
            None,
            LogBody::Checkpoint {
                members: vec![
                    LogMember::new("alice", Role::Owner, &alice.public()),
                    LogMember::new("bob", Role::Editor, &bob.public()),
                    LogMember::new("eve", Role::Viewer, &eve.public()),
                ],
                epoch: 1,
                key_commit: key_commitment("v", 1, &keys::VaultKey::generate()),
            },
            1,
        );
        let share = LogEntry::sign(
            &alice,
            "alice",
            "v",
            Some(&first),
            LogBody::Share {
                object_id: "n1".into(),
                member: LogMember::new("rita", Role::Viewer, &rita.public()),
            },
            2,
        );
        let mut log = MemberLog::verify("v", &alice.public(), vec![first, share], None).unwrap();
        let shown: BTreeMap<String, AccountPqKeys> = [
            ("bob", &bob),
            ("rita", &rita),
            // Eve's as the server shows them: someone else's.
            ("eve", &bob),
        ]
        .into_iter()
        .map(|(id, a)| (id.to_string(), AccountPqKeys::new(id, a.sign_pq_keys(id))))
        .collect();
        let mut pins = BTreeMap::new();
        let state = log.state.clone().unwrap();
        let (bodies, refused) = pq::pq_keys_entries(&state, "alice", &alice, &shown, &mut pins);
        let who: Vec<&str> = bodies.iter().filter_map(|b| b.subject()).collect();
        assert_eq!(who, vec!["alice", "bob", "rita"]);
        assert_eq!(refused, vec![("eve".to_string(), Refusal::Invalid)]);
        assert_eq!(pins.len(), 2, "Bob's and Rita's pinned");
        // Signed as the log says, one after the other.
        for body in bodies {
            let e = log.next(&alice, "alice", "v", body, 3).unwrap();
            assert!(e.pq_signature.is_some());
            log.accept(e).unwrap();
        }
        let s = log.state.as_ref().unwrap();
        assert_eq!(s.pq("alice"), Some(&alice.pq_public()));
        assert_eq!(log.pq_of("rita", &rita.public()), Some(&rita.pq_public()));
        let next = log
            .next(
                &alice,
                "alice",
                "v",
                LogBody::RequireSigned { from_seq: 0 },
                4,
            )
            .unwrap();
        assert!(next.pq_signature.is_some());
        log.accept(next).unwrap();
        // Pinned otherwise: refused, nothing written.
        let mut other_pins = BTreeMap::from([("bob".to_string(), rita.pq_public().pin())]);
        let fresh = MemberLog::verify("v", &alice.public(), log.entries[..2].to_vec(), None)
            .unwrap()
            .state
            .unwrap();
        let (bodies, refused) =
            pq::pq_keys_entries(&fresh, "alice", &alice, &shown, &mut other_pins);
        assert!(bodies.iter().all(|b| b.subject() != Some("bob")));
        assert!(refused.contains(&("bob".to_string(), Refusal::Changed)));
    }

    /// Two entries signed together (`next_after`): when the first gives us
    /// our keys, the second is signed with both halves too.
    #[test]
    fn an_entry_after_our_own_keys_is_signed_with_both_halves() {
        use crate::members::MemberLog;
        use notekpr_core::memberlog::{LogBody, LogEntry, LogMember, key_commitment};
        use notekpr_core::protocol::Role;
        let alice = AccountSecret::generate();
        let first = LogEntry::sign(
            &alice,
            "alice",
            "v",
            None,
            LogBody::Checkpoint {
                members: vec![LogMember::new("alice", Role::Owner, &alice.public())],
                epoch: 1,
                key_commit: key_commitment("v", 1, &keys::VaultKey::generate()),
            },
            1,
        );
        let mut log = MemberLog::verify("v", &alice.public(), vec![first], None).unwrap();
        let own = log
            .next(
                &alice,
                "alice",
                "v",
                LogBody::PqKeys {
                    member: LogMember::new("alice", Role::Owner, &alice.public())
                        .with_pq(Some(alice.pq_public())),
                },
                2,
            )
            .unwrap();
        let then = log
            .next_after(
                &alice,
                "alice",
                "v",
                Some(&own),
                LogBody::RequireSigned { from_seq: 0 },
                2,
            )
            .unwrap();
        assert!(then.pq_signature.is_some());
        log.accept(own).unwrap();
        log.accept(then).unwrap();
    }

    /// Grants signed again go in batches that fit a request's 1 MiB, both
    /// halves each, with ids as long as the server's.
    #[test]
    fn a_batch_of_grants_fits_a_request() {
        use crate::members::GRANTS_PER_REQUEST;
        use notekpr_core::protocol::{GrantSignature, SignGrantsRequest};
        let id = "x".repeat(36);
        let grants = (0..GRANTS_PER_REQUEST)
            .map(|_| GrantSignature {
                user_id: id.clone(),
                epoch: u32::MAX,
                signature: vec![0xff; 64],
                pq_signature: Some(vec![0xff; notekpr_core::crypto::ML_DSA_SIGNATURE_LEN]),
            })
            .collect();
        let body = serde_json::to_vec(&SignGrantsRequest { grants }).unwrap();
        assert!(body.len() < 1024 * 1024 * 9 / 10, "{} bytes", body.len());
    }

    /// An owner's keys go into the log only once every grant has both
    /// halves: they're told apart from the others'.
    #[test]
    fn owners_keys_are_told_apart() {
        use notekpr_core::memberlog::{LogBody, LogEntry, LogMember, LogState, key_commitment};
        use notekpr_core::protocol::Role;
        let (alice, bob) = (AccountSecret::generate(), AccountSecret::generate());
        let first = LogEntry::sign(
            &alice,
            "alice",
            "v",
            None,
            LogBody::Checkpoint {
                members: vec![
                    LogMember::new("alice", Role::Owner, &alice.public()),
                    LogMember::new("bob", Role::Editor, &bob.public()),
                ],
                epoch: 1,
                key_commit: key_commitment("v", 1, &keys::VaultKey::generate()),
            },
            1,
        );
        let state = LogState::verify("v", &alice.public(), &[first]).unwrap();
        let mut pins = BTreeMap::new();
        let shown = [(
            "bob".to_string(),
            AccountPqKeys::new("bob", bob.sign_pq_keys("bob")),
        )]
        .into_iter()
        .collect();
        let (bodies, _) = pq::pq_keys_entries(&state, "alice", &alice, &shown, &mut pins);
        let (owners, others) = pq::owners_keys_apart(&state, bodies);
        let who = |b: &[LogBody]| {
            b.iter()
                .filter_map(|b| b.subject().map(str::to_string))
                .collect::<Vec<_>>()
        };
        assert_eq!(who(&owners), vec!["alice"]);
        assert_eq!(who(&others), vec!["bob"]);
    }

    /// Other post-quantum keys for `id` than `account`'s own, yet with
    /// every signature checking out with `account` (what a changed pin
    /// looks like).
    fn others_vouched_for(account: &AccountSecret, id: &str) -> AccountPqKeys {
        let mallory = AccountSecret::generate();
        let mut others = mallory.sign_pq_keys(id);
        others.ml_dsa_by_ed25519 = account
            .sign(&keys::ml_dsa_key_statement(id, &others.keys.ml_dsa_public))
            .to_vec();
        others.kem_by_ed25519 = account
            .sign(&keys::account_kem_statement(
                id,
                notekpr_core::crypto::KEM_SUITE,
                &others.keys.kem_public,
            ))
            .to_vec();
        AccountPqKeys::new(id, others)
    }

    fn keys_of(id: &str, a: &AccountSecret) -> AccountPqKeys {
        AccountPqKeys::new(id, a.sign_pq_keys(id))
    }

    fn public_user(id: &str, key: Option<PublicAccountKey>) -> PublicUser {
        PublicUser {
            id: id.into(),
            display_name: id.into(),
            email: None,
            kind: PrincipalKind::Human,
            account_key: key,
        }
    }

    fn own_key(id: &str, a: &AccountSecret) -> PublicAccountKey {
        PublicAccountKey::new(id, 1, &a.public(), &a.sign_account_key(id, 1))
    }

    /// What both apps do once they fetched what the server shows: new keys
    /// pinned (in `new_pins` only), pinned ones held to, ours added.
    #[test]
    fn people_are_checked_and_pinned_as_apps_do() {
        let (alice, bob, carol, dave, erin) = (
            AccountSecret::generate(),
            AccountSecret::generate(),
            AccountSecret::generate(),
            AccountSecret::generate(),
            AccountSecret::generate(),
        );
        let (bp, cp, dp, ep) = (bob.public(), carol.public(), dave.public(), erin.public());
        // Carol pinned with the keys she shows; Dave with keys he no longer
        // shows; Erin with other keys than she shows.
        let pins = BTreeMap::from([
            ("carol".to_string(), carol.pq_public().pin()),
            ("dave".to_string(), dave.pq_public().pin()),
            ("erin".to_string(), erin.pq_public().pin()),
        ]);
        let before = pins.clone();
        let shown: BTreeMap<String, AccountPqKeys> = [
            ("bob".to_string(), keys_of("bob", &bob)),
            ("carol".to_string(), keys_of("carol", &carol)),
            ("erin".to_string(), others_vouched_for(&erin, "erin")),
        ]
        .into_iter()
        .collect();
        let people = [("bob", &bp), ("carol", &cp), ("dave", &dp), ("erin", &ep)];
        let checked = pq::check_people(&pins, Some(("alice", &alice)), people, &shown, None);
        assert_eq!(pins, before, "the pins given stay as they are");
        // New: sealed to, and pinned; only Bob's pin is new.
        assert!(checked.kem.has("bob"));
        assert_eq!(
            checked.new_pins,
            BTreeMap::from([("bob".to_string(), bob.pq_public().pin())])
        );
        // As pinned: sealed to.
        assert_eq!(checked.kem.pq("carol"), Some(&carol.pq_public()));
        // Missing and changed: refused, with why.
        assert_eq!(
            checked.refused,
            vec![
                ("dave".to_string(), Refusal::Missing),
                ("erin".to_string(), Refusal::Changed)
            ]
        );
        assert!(checked.refuses("dave") && checked.refuses("erin"));
        assert!(checked.kem.refuses("dave") && checked.kem.refuses("erin"));
        assert!(!checked.refuses("bob") && !checked.refuses("carol"));
        // Ours, derived from our account.
        assert_eq!(checked.kem.pq("alice"), Some(&alice.pq_public()));

        // Without our account (an app that hasn't it): ours isn't added.
        let checked = pq::check_people(&pins, None, people, &shown, None);
        assert!(!checked.kem.has("alice") && checked.kem.has("bob"));

        // Someone pinned whom the app leaves out: `kem` refuses them, but
        // they aren't among those the check refused.
        let checked = pq::check_people(&pins, None, [("bob", &bp)], &shown, None);
        assert!(checked.kem.refuses("carol") && !checked.refuses("carol"));
        assert!(checked.refused.is_empty());

        // Keys that don't verify with the account key, or are for someone
        // else: refused, never pinned.
        let mallory = AccountSecret::generate();
        let forged: BTreeMap<String, AccountPqKeys> = [
            ("bob".to_string(), keys_of("bob", &mallory)),
            ("frank".to_string(), keys_of("bob", &bob)),
        ]
        .into_iter()
        .collect();
        let checked = pq::check_people(
            &BTreeMap::new(),
            None,
            [("bob", &bp), ("frank", &bp)],
            &forged,
            None,
        );
        assert_eq!(
            checked.refused,
            vec![
                ("bob".to_string(), Refusal::Invalid),
                ("frank".to_string(), Refusal::Invalid)
            ]
        );
        assert!(checked.new_pins.is_empty());

        // Nobody has keys yet: sealed to with X25519, nothing pinned.
        let checked = pq::check_people(
            &BTreeMap::new(),
            None,
            [("bob", &bp)],
            &BTreeMap::new(),
            None,
        );
        assert!(!checked.kem.has("bob") && !checked.kem.refuses("bob"));
        assert!(checked.refused.is_empty() && checked.new_pins.is_empty());
    }

    /// With the vault's membership log, the keys it has are what's sealed
    /// to, and the server must show them, pinned or not.
    #[test]
    fn people_are_checked_against_the_log() {
        use crate::members::MemberLog;
        use notekpr_core::memberlog::{LogBody, LogEntry, LogMember, key_commitment};
        use notekpr_core::protocol::Role;
        let (alice, bob) = (AccountSecret::generate(), AccountSecret::generate());
        let bp = bob.public();
        let first = LogEntry::sign(
            &alice,
            "alice",
            "v",
            None,
            LogBody::Checkpoint {
                members: vec![
                    LogMember::new("alice", Role::Owner, &alice.public()),
                    LogMember::new("bob", Role::Editor, &bp),
                ],
                epoch: 1,
                key_commit: key_commitment("v", 1, &keys::VaultKey::generate()),
            },
            1,
        );
        let mut log = MemberLog::verify("v", &alice.public(), vec![first], None).unwrap();
        let body = LogBody::PqKeys {
            member: LogMember::new("bob", Role::Editor, &bp).with_pq(Some(bob.pq_public())),
        };
        let e = log.next(&alice, "alice", "v", body, 2).unwrap();
        log.accept(e).unwrap();
        let none = BTreeMap::new();
        let pins = BTreeMap::new();

        // Hidden, though never pinned: refused with the log, X25519 without.
        let checked = pq::check_people(&pins, None, [("bob", &bp)], &none, Some(&log));
        assert_eq!(checked.refused, vec![("bob".to_string(), Refusal::Missing)]);
        let checked = pq::check_people(&pins, None, [("bob", &bp)], &none, None);
        assert!(checked.refused.is_empty() && !checked.kem.has("bob"));

        // Others than the log's, though his account key vouches for them:
        // refused with the log, pinned without.
        let others = BTreeMap::from([("bob".to_string(), others_vouched_for(&bob, "bob"))]);
        let checked = pq::check_people(&pins, None, [("bob", &bp)], &others, Some(&log));
        assert_eq!(checked.refused, vec![("bob".to_string(), Refusal::Changed)]);
        assert!(checked.new_pins.is_empty());
        let checked = pq::check_people(&pins, None, [("bob", &bp)], &others, None);
        assert!(checked.refused.is_empty() && checked.new_pins.contains_key("bob"));

        // The log's: sealed to, and pinned.
        let same = BTreeMap::from([("bob".to_string(), keys_of("bob", &bob))]);
        let checked = pq::check_people(&pins, None, [("bob", &bp)], &same, Some(&log));
        assert_eq!(checked.kem.pq("bob"), Some(&bob.pq_public()));
        assert_eq!(checked.new_pins["bob"], bob.pq_public().pin());
    }

    /// Keeping a check's pins never replaces one there: made meanwhile, or
    /// kept from another of the person's apps.
    #[test]
    fn keeping_pins_never_replaces_one() {
        let checked = pq::KemCheck {
            new_pins: BTreeMap::from([
                ("bob".to_string(), "new-bob".to_string()),
                ("carol".to_string(), "new-carol".to_string()),
            ]),
            ..Default::default()
        };
        let mut pins = BTreeMap::from([("bob".to_string(), "kept-bob".to_string())]);
        checked.keep_pins(&mut pins);
        assert_eq!(
            pins,
            BTreeMap::from([
                ("bob".to_string(), "kept-bob".to_string()),
                ("carol".to_string(), "new-carol".to_string()),
            ])
        );
        let mut pins = BTreeMap::from([("dave".to_string(), "kept-dave".to_string())]);
        pq::keep_pins(&mut pins, &BTreeMap::new());
        assert_eq!(pins.len(), 1);
    }

    /// The key pairs a log or an owner proof gives: new pins for people
    /// whose account key is pinned, as `memberlog::check_pq_pins` says.
    #[test]
    fn bindings_give_the_pins_they_make() {
        let (alice, bob, carol) = (
            AccountSecret::generate(),
            AccountSecret::generate(),
            AccountSecret::generate(),
        );
        let (ap, bp, cp) = (alice.public(), bob.public(), carol.public());
        let (aq, bq, cq) = (alice.pq_public(), bob.pq_public(), carol.pq_public());
        let pins = BTreeMap::from([("bob".to_string(), bp.fingerprint())]);
        let pq_pins = BTreeMap::new();
        // Bob's account key is pinned: his keys get pinned; Carol's isn't:
        // left as is.
        let new = pq::check_bindings(
            [("alice", &ap, &aq), ("bob", &bp, &bq), ("carol", &cp, &cq)],
            ("alice", &alice),
            &pins,
            &pq_pins,
        )
        .unwrap();
        assert_eq!(new, BTreeMap::from([("bob".to_string(), bq.pin())]));
        assert!(pq_pins.is_empty(), "the pins given stay as they are");
        // Pinned already: nothing new.
        let new = pq::check_bindings([("bob", &bp, &bq)], ("alice", &alice), &pins, &new).unwrap();
        assert!(new.is_empty());
        // Other keys than pinned, or than ours: who has them.
        let pinned = BTreeMap::from([("bob".to_string(), bq.pin())]);
        assert_eq!(
            pq::check_bindings([("bob", &bp, &cq)], ("alice", &alice), &pins, &pinned),
            Err("bob".to_string())
        );
        assert_eq!(
            pq::check_bindings([("alice", &ap, &cq)], ("alice", &alice), &pins, &pinned),
            Err("alice".to_string())
        );
    }

    /// Someone's account key as the server shows them: for them, and
    /// signed by itself.
    #[test]
    fn an_account_key_shown_is_theirs_and_self_signed() {
        let (bob, mallory) = (AccountSecret::generate(), AccountSecret::generate());
        let ok = public_user("bob", Some(own_key("bob", &bob)));
        assert_eq!(pq::shown_account_key(&ok), Some(bob.public()));
        assert_eq!(pq::shown_account_key(&public_user("bob", None)), None);
        // Someone else's.
        let wrong_id = public_user("bob", Some(own_key("carol", &bob)));
        assert_eq!(pq::shown_account_key(&wrong_id), None);
        // Not signed by itself.
        let forged =
            PublicAccountKey::new("bob", 1, &bob.public(), &mallory.sign_account_key("bob", 1));
        assert_eq!(
            pq::shown_account_key(&public_user("bob", Some(forged))),
            None
        );
    }

    /// What a second half of someone's signature is checked with: the keys
    /// shown, if their account key vouches for them and they're pinned.
    #[test]
    fn pinned_keys_are_vouched_for_and_pinned() {
        let (bob, mallory) = (AccountSecret::generate(), AccountSecret::generate());
        let account = bob.public();
        let pin = bob.pq_public().pin();
        let theirs = keys_of("bob", &bob);
        assert_eq!(
            pq::pinned_keys(&pin, &account, &theirs),
            Some(bob.pq_public())
        );
        // Another pin: not those.
        let other_pin = mallory.pq_public().pin();
        assert_eq!(pq::pinned_keys(&other_pin, &account, &theirs), None);
        // Not vouched for by his account key.
        assert_eq!(
            pq::pinned_keys(&pin, &account, &keys_of("bob", &mallory)),
            None
        );
        // Vouched for, but other keys than pinned.
        assert_eq!(
            pq::pinned_keys(&pin, &account, &others_vouched_for(&bob, "bob")),
            None
        );
    }

    /// After an account reset was accepted: the new keys' pin (replacing
    /// the old one), if they're theirs and the new account key vouches for
    /// them.
    #[test]
    fn a_reset_account_is_pinned_again() {
        let (old, new, mallory) = (
            AccountSecret::generate(),
            AccountSecret::generate(),
            AccountSecret::generate(),
        );
        let account = new.public();
        assert_eq!(
            pq::repin("bob", &account, Some(&keys_of("bob", &new))),
            Some(new.pq_public().pin())
        );
        // None shown: the pin stays.
        assert_eq!(pq::repin("bob", &account, None), None);
        // Someone else's, though the account key vouches for them.
        assert_eq!(
            pq::repin("bob", &account, Some(&keys_of("carol", &new))),
            None
        );
        // Not vouched for by the new account key (the old one's, say).
        assert_eq!(
            pq::repin("bob", &account, Some(&keys_of("bob", &old))),
            None
        );
        assert_eq!(
            pq::repin("bob", &account, Some(&keys_of("bob", &mallory))),
            None
        );
    }

    /// The part of the warnings both apps share, as they've said it.
    #[test]
    fn refusals_read_as_the_apps_warn() {
        assert_eq!(Refusal::Changed.phrase(), "changed");
        assert_eq!(Refusal::Missing.phrase(), "are missing");
        assert_eq!(Refusal::Invalid.phrase(), "don't check out");
    }
}
