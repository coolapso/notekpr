//! Notes shared one by one (docs/protocol.md §5.1): each note's own keys,
//! and what the people a note is shared with get — that note, counted in
//! its own positions, never the vault's sequence numbers or the note's
//! history from before it was shared.

use crate::common::*;
use notekpr_core::crypto::Purpose;
use notekpr_core::doc::{EntryKind, IndexDoc, NoteDoc};
use notekpr_core::engine::VaultMeta;
use notekpr_core::protocol::*;
use notekpr_core::random_id;
use reqwest::Method;

/// Someone a single note is shared with finds, of the vault's people, only
/// whoever shared it and its owners — by name, not by address, and without
/// it — and looks up by id only them and who wrote in the note. The vault's
/// members find them as anyone they share with (they see them in the
/// note's shares), and each other.
#[tokio::test]
async fn note_recipients_find_only_who_shared_with_them() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &carol.id, Role::Editor).await.unwrap();
    share_note(&alice, &v, "n", &bob).await;
    let search = |u: &User, q: &str| {
        let (api, q) = (u.api.clone(), q.to_string());
        async move {
            api.get::<Vec<PublicUser>>(&format!("/users/search?q={q}"))
                .await
        }
    };
    fn ids(found: &[PublicUser]) -> Vec<&str> {
        found.iter().map(|u| u.id.as_str()).collect()
    }

    let found = search(&bob, "al").await;
    assert_eq!(ids(&found), [alice.id.as_str()]);
    assert_eq!(found[0].email, None);
    for q in ["alice%40example.com", "ca", "carol%40example.com"] {
        assert!(search(&bob, q).await.is_empty(), "{q}");
    }
    // Nor looked up by id: the owner, yes; a member who didn't write in the
    // note, no (as if there were nobody).
    let lookup = |u: &User, id: &str| {
        let (api, path) = (u.api.clone(), format!("/users/{id}"));
        async move { api.status::<()>(Method::GET, &path, None).await }
    };
    assert_eq!(lookup(&bob, &alice.id).await, 200);
    assert_eq!(lookup(&bob, &carol.id).await, 404);
    assert_eq!(lookup(&carol, &bob.id).await, 200);

    let found = search(&carol, "bob%40example.com").await;
    assert_eq!(ids(&found), [bob.id.as_str()]);
    assert_eq!(found[0].email.as_deref(), Some("bob@example.com"));

    let found = search(&carol, "alice%40example.com").await;
    assert_eq!(ids(&found), [alice.id.as_str()]);
    assert_eq!(found[0].email.as_deref(), Some("alice@example.com"));
}

#[tokio::test]
async fn individual_note_sharing() {
    use notekpr_core::engine;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Private").await;
    let index = IndexDoc::new();
    let n1 = NoteDoc::new();
    let n2 = NoteDoc::new();
    let ui = index
        .create("n1", "Plans/Trip.md", EntryKind::Note, 1)
        .unwrap();
    let u1 = n1.set_text("trip to the coast").unwrap();
    let u2 = n2.set_text("private diary").unwrap();
    alice
        .push(
            &v,
            vec![
                alice.encrypt_update(&v, INDEX_OBJECT_ID, &ui),
                alice.encrypt_update(&v, "n1", &u1),
                alice.encrypt_update(&v, "n2", &u2),
            ],
        )
        .await
        .unwrap();
    let blob = alice
        .ring(&v)
        .encrypt(Purpose::Attachment, "a1", b"photo")
        .unwrap();
    alice
        .api
        .raw()
        .put(format!("{}/vaults/{v}/attachments/a1", srv.base))
        .bearer_auth(alice.api.token.clone().unwrap())
        .body(blob)
        .send()
        .await
        .unwrap();

    // Some history from before sharing (encrypted with the vault key).
    let pre = CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq: 3,
        payload: alice
            .ring(&v)
            .encrypt(Purpose::Snapshot, "n1", &n1.encode_state())
            .unwrap(),
        signature: None,
        carries: false,
    };
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &format!("/vaults/{v}/objects/n1/snapshots"),
                Some(&pre)
            )
            .await,
        201
    );

    // A snapshot that misses earlier changes of the note is refused, and so
    // is one older than the newest existing snapshot (covers 3): readers would
    // otherwise get that one, which they can't decrypt.
    for covers in [1, 2] {
        let (_, bad_req) = engine::start_sharing(
            alice.ring(&v),
            "n1",
            &engine::ObjectMeta::titled("Trip"),
            &n1.encode_state(),
            covers,
        )
        .unwrap();
        assert_eq!(
            alice
                .api
                .status(
                    Method::PUT,
                    &format!("/vaults/{v}/objects/n1/key"),
                    Some(&bad_req)
                )
                .await,
            412,
            "covers_seq {covers}"
        );
    }

    // Alice shares n1 only.
    let (ring, req) = engine::start_sharing(
        alice.ring(&v),
        "n1",
        &engine::ObjectMeta::titled("Trip"),
        &n1.encode_state(),
        3,
    )
    .unwrap();
    let _: () = alice
        .api
        .put(&format!("/vaults/{v}/objects/n1/key"), &req)
        .await;
    let bob_pub: PublicUser = bob.public();
    let env = engine::object_share_envelope(
        &ring,
        "n1",
        &bob_pub,
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let _: ObjectShareInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n1/shares"),
            &AddObjectShareRequest {
                user_id: bob.id.clone(),
                role: Role::Editor,
                envelope: env,
                log_entry: None,
                invitation_id: Some(
                    alice
                        .invited_and_accepted(&v, Some("n1"), &bob.id, Role::Editor)
                        .await
                        .unwrap()
                        .0,
                ),
            },
        )
        .await;
    // Adding a vault member as a note recipient is pointless and refused.
    let shares: Vec<ObjectShareInfo> = alice
        .api
        .get(&format!("/vaults/{v}/objects/n1/shares"))
        .await;
    assert_eq!(shares.len(), 1);

    // Bob sees it under "shared with me" and can read it with the document key only.
    let mine: Vec<SharedNote> = bob.api.get("/shares").await;
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].owner.id, alice.id);
    // Her name and key, not her address.
    assert_eq!(mine[0].owner.email, None);
    let keys: ObjectKeysResponse = bob.api.get(&format!("/vaults/{v}/objects/n1/keys")).await;
    let bring =
        engine::object_keyring_for_recipient(&bob.account, &bob.id, &v, &keys, None).unwrap();
    assert_eq!(
        engine::ObjectMeta::decrypt(&bring, "n1", mine[0].encrypted_meta.as_ref().unwrap())
            .unwrap()
            .title,
        "Trip"
    );
    let mut br = engine::VaultReplica::for_shared_notes(&v);
    br.role = keys.role;
    br.doc_keys.insert("n1".into(), bring.clone());
    let ch: ChangesResponse = bob
        .api
        .get(&format!("/vaults/{v}/objects/n1/changes?since=0"))
        .await;
    assert!(ch.updates.iter().all(|u| u.object_id == "n1"));
    let (applied, errs) = br.apply_changes(&ch);
    assert!(errs.is_empty(), "{errs:?}");
    assert!(applied.objects.contains("n1"));
    assert_eq!(br.note_text("n1"), "trip to the coast");
    // The note's history from before it was shared is never handed out.
    let ch: ChangesResponse = bob
        .api
        .get(&format!(
            "/vaults/{v}/objects/n1/changes?since=0&snapshots=false"
        ))
        .await;
    assert!(ch.updates.is_empty() && ch.snapshots.is_empty());
    let bob_snaps: Vec<SnapshotInfo> = bob
        .api
        .get(&format!("/vaults/{v}/objects/n1/snapshots"))
        .await;
    let alice_snaps: Vec<SnapshotInfo> = alice
        .api
        .get(&format!("/vaults/{v}/objects/n1/snapshots"))
        .await;
    assert_eq!((bob_snaps.len(), alice_snaps.len()), (1, 2));
    assert_eq!(
        bob.api
            .status::<()>(
                Method::GET,
                &format!("/vaults/{v}/objects/n1/snapshots/{}", pre.snapshot_id),
                None
            )
            .await,
        404
    );
    let st: ObjectState = bob.api.get(&format!("/vaults/{v}/objects/n1")).await;
    assert!(st.updates.is_empty() && st.snapshot.is_some_and(|s| s.id == bob_snaps[0].id));

    // Nothing else of the vault is reachable.
    for path in [
        format!("/vaults/{v}"),
        format!("/vaults/{v}/changes?since=0"),
        format!("/vaults/{v}/keys"),
        format!("/vaults/{v}/members"),
        format!("/vaults/{v}/objects/n2"),
        format!("/vaults/{v}/objects/index"),
        format!("/vaults/{v}/objects/n2/keys"),
        format!("/vaults/{v}/attachments/a1"),
        format!("/vaults/{v}/objects/n1/shares"),
    ] {
        assert_eq!(
            bob.api.status::<()>(Method::GET, &path, None).await,
            404,
            "{path}"
        );
    }
    let vaults: Vec<VaultInfo> = bob.api.get("/vaults").await;
    assert!(vaults.is_empty());
    // Bob can't share it further or change its key.
    let carol_pub: PublicUser = carol.public();
    let env = engine::object_share_envelope(
        &bring,
        "n1",
        &carol_pub,
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let st = bob
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/objects/n1/shares"),
            Some(&AddObjectShareRequest {
                user_id: carol.id.clone(),
                role: Role::Viewer,
                envelope: env,
                log_entry: None,
                invitation_id: None,
            }),
        )
        .await;
    assert_eq!(st, 404);

    // Live: Bob subscribes to the single note and only gets its activity.
    let mut wb = Ws::connect(&srv.ws, bob.api.token.as_ref().unwrap()).await;
    wb.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: None,
        object_id: Some("n1".into()),
    })
    .await;
    wb.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;
    // Bob can't subscribe to the whole vault.
    wb.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: Some(0),
        object_id: None,
    })
    .await;
    wb.until(|m| {
        matches!(m, ServerMessage::Error { code, .. } if code == "not_found").then_some(())
    })
    .await;
    let mut ar = engine::VaultReplica::new(
        &v,
        Role::Owner,
        alice.ring(&v).clone(),
        VaultMeta::named("Private"),
    );
    let vkeys: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    ar.doc_keys = engine::object_keyrings(alice.ring(&v), &vkeys);
    ar.shared = engine::shared_objects(&vkeys);
    assert!(ar.is_shared_object("n1"));
    assert!(!ar.is_shared_object("n2"));
    let p_private = ar
        .local_change("n2", n2.set_text("private diary, more").unwrap())
        .unwrap();
    alice.push(&v, vec![p_private]).await.unwrap();
    let p_shared = ar
        .local_change("n1", n1.set_text("trip to the coast in May").unwrap())
        .unwrap();
    alice.push(&v, vec![p_shared]).await.unwrap();
    let up = wb
        .until(|m| match m {
            ServerMessage::Update { update, .. } => Some(update.clone()),
            _ => None,
        })
        .await;
    assert_eq!(up.object_id, "n1");
    br.apply_update(&up).unwrap();
    assert_eq!(br.note_text("n1"), "trip to the coast in May");

    // A client that still encrypts the shared note with the vault key is told to reload keys.
    let stale = alice.encrypt_update(&v, "n1", &n1.set_text("stale").unwrap());
    let resp = alice.push(&v, vec![stale]).await.unwrap();
    assert_eq!(resp.rejected[0].code, REJECT_STALE_KEY);
    assert!(resp.results.is_empty());

    // Bob edits (editor share); Alice reads it with the document key.
    let pb = br
        .local_change(
            "n1",
            br.notes
                .get("n1")
                .unwrap()
                .set_text("trip to the coast in May, with Bob")
                .unwrap(),
        )
        .unwrap();
    bob.push(&v, vec![pb.clone()]).await.unwrap();
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let (_, errs) = ar.apply_changes(&ch);
    assert!(
        errs.iter()
            .all(|e| e.to_string().contains("epoch") || e.to_string().contains("decrypt"))
    );
    assert_eq!(ar.note_text("n1"), "trip to the coast in May, with Bob");
    // Bob can't write to other notes (even with a valid-looking payload).
    let other = br.local_change("n1", vec![]).ok();
    let _ = other;
    let forged = PushUpdate {
        object_id: "n2".into(),
        client_update_id: random_id(),
        payload: pb.payload.clone(),
        signature: None,
        kind: Default::default(),
    };
    assert_eq!(bob.push(&v, vec![forged]).await.unwrap_err().0, 404);

    // Viewer shares are read-only.
    let carol_env = engine::object_share_envelope(
        &ring,
        "n1",
        &carol_pub,
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let _: ObjectShareInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n1/shares"),
            &AddObjectShareRequest {
                user_id: carol.id.clone(),
                role: Role::Viewer,
                envelope: carol_env,
                log_entry: None,
                invitation_id: Some(
                    alice
                        .invited_and_accepted(&v, Some("n1"), &carol.id, Role::Viewer)
                        .await
                        .unwrap()
                        .0,
                ),
            },
        )
        .await;
    let ckeys: ObjectKeysResponse = carol.api.get(&format!("/vaults/{v}/objects/n1/keys")).await;
    let cring =
        engine::object_keyring_for_recipient(&carol.account, &carol.id, &v, &ckeys, None).unwrap();
    let mut cr = engine::VaultReplica::for_shared_notes(&v);
    cr.doc_keys.insert("n1".into(), cring);
    let ch: ChangesResponse = carol
        .api
        .get(&format!("/vaults/{v}/objects/n1/changes?since=0"))
        .await;
    cr.apply_changes(&ch);
    assert_eq!(cr.note_text("n1"), "trip to the coast in May, with Bob");
    let pc = cr
        .local_change(
            "n1",
            cr.notes
                .get("n1")
                .unwrap()
                .set_text("carol was here")
                .unwrap(),
        )
        .unwrap();
    assert_eq!(carol.push(&v, vec![pc]).await.unwrap_err().0, 403);

    // Revoking Bob: the note's new key, for everyone else, comes with it.
    let remaining: Vec<ObjectShareInfo> = alice
        .api
        .get(&format!("/vaults/{v}/objects/n1/shares"))
        .await;
    let users: Vec<PublicUser> = remaining
        .into_iter()
        .map(|s| s.user)
        .filter(|u| u.id != bob.id)
        .collect();
    let (next, rot) = engine::rotate_object_key(
        alice.ring(&v),
        &ring,
        "n1",
        &engine::ObjectMeta::titled("Trip"),
        &users,
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let bob_share = format!("/vaults/{v}/objects/n1/shares/{}", bob.id);
    let unshare = |rotation| RemoveShareRequest {
        log_entry: None,
        rotation,
    };
    // Never without it; and it must cover exactly the remaining recipients,
    // or nothing changes.
    assert_eq!(
        alice
            .api
            .status(Method::DELETE, &bob_share, Some(&unshare(None)))
            .await,
        400
    );
    let mut wrong = rot.clone();
    wrong.envelopes.clear();
    assert_eq!(
        alice
            .api
            .status(Method::DELETE, &bob_share, Some(&unshare(Some(wrong))))
            .await,
        409
    );
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/vaults/{v}/objects/n1"), None)
            .await,
        200
    );
    assert_eq!(
        alice
            .api
            .status(Method::DELETE, &bob_share, Some(&unshare(Some(rot))))
            .await,
        204
    );
    // The note's new key is announced to everyone but him.
    let rotated_first = wb
        .until(|m| match m {
            ServerMessage::ObjectEvent { event, .. } => match event {
                ObjectEventKind::AccessRevoked => Some(false),
                ObjectEventKind::KeyRotated => Some(true),
                _ => None,
            },
            _ => None,
        })
        .await;
    assert!(!rotated_first);
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/vaults/{v}/objects/n1"), None)
            .await,
        404
    );
    ar.doc_keys.insert("n1".into(), next);
    let pn = ar
        .local_change(
            "n1",
            ar.notes
                .get("n1")
                .unwrap()
                .set_text("new plan, bob not invited")
                .unwrap(),
        )
        .unwrap();
    alice.push(&v, vec![pn.clone()]).await.unwrap();
    assert!(bring.decrypt(Purpose::Update, "n1", &pn.payload).is_err());
    // Content under the old document key is rejected now.
    let old = br
        .local_change("n1", br.notes.get("n1").unwrap().set_text("x").unwrap())
        .unwrap();
    let resp = alice
        .push(
            &v,
            vec![PushUpdate {
                object_id: "n1".into(),
                client_update_id: random_id(),
                payload: old.payload,
                signature: None,
                kind: Default::default(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(resp.rejected[0].code, REJECT_STALE_KEY);
    // Carol still reads everything through the key chain.
    let ckeys: ObjectKeysResponse = carol.api.get(&format!("/vaults/{v}/objects/n1/keys")).await;
    let cring =
        engine::object_keyring_for_recipient(&carol.account, &carol.id, &v, &ckeys, None).unwrap();
    assert!(
        !cring
            .decrypt(Purpose::Update, "n1", &pn.payload)
            .unwrap()
            .is_empty()
    );
    let _ = &mut bob;

    // Renaming updates the title recipients see.
    let (_, cur) = {
        let r = &ar.doc_keys["n1"];
        (0, r.clone())
    };
    let meta = engine::ObjectMeta::titled("Coast trip")
        .encrypt(&cur, "n1")
        .unwrap();
    let _: () = alice
        .api
        .put(
            &format!("/vaults/{v}/objects/n1/meta"),
            &ObjectMetaUpdate {
                encrypted_meta: meta,
            },
        )
        .await;
    let mine: Vec<SharedNote> = carol.api.get("/shares").await;
    assert_eq!(
        engine::ObjectMeta::decrypt(&cring, "n1", mine[0].encrypted_meta.as_ref().unwrap())
            .unwrap()
            .title,
        "Coast trip"
    );

    // Members get the note keys through the vault keys response (also after rotation).
    let vkeys: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    assert_eq!(vkeys.objects.len(), 2);
    let rings = engine::object_keyrings(alice.ring(&v), &vkeys);
    assert!(
        rings["n1"]
            .decrypt(Purpose::Update, "n1", &pn.payload)
            .is_ok()
    );

    // Purging the note removes every share.
    assert_eq!(
        alice
            .api
            .status::<()>(Method::DELETE, &format!("/vaults/{v}/objects/n1"), None)
            .await,
        204
    );
    let mine: Vec<SharedNote> = carol.api.get("/shares").await;
    assert!(mine.is_empty());
}

#[tokio::test]
async fn removed_members_lose_per_note_subscriptions() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();
    let note = NoteDoc::new();
    let u = note.set_text("hello").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n1", &u)])
        .await
        .unwrap();

    // As a member, Bob subscribes to a single note of the vault.
    let mut wb = Ws::connect(&srv.ws, bob.api.token.as_ref().unwrap()).await;
    wb.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: None,
        object_id: Some("n1".into()),
    })
    .await;
    wb.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;

    // Removing him from the vault ends that subscription as well.
    assert_eq!(alice.remove(&v, &bob.id).await, 204);
    wb.until(|m| {
        matches!(
            m,
            ServerMessage::ObjectEvent {
                event: ObjectEventKind::AccessRevoked,
                ..
            }
        )
        .then_some(())
    })
    .await;
    let later = note.set_text("hello, written after Bob left").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n1", &later)])
        .await
        .unwrap();
    let update = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        wb.until(|m| matches!(m, ServerMessage::Update { .. }).then_some(())),
    )
    .await;
    assert!(update.is_err(), "a removed member still received an update");
}

/// People a single note is shared with count in that note's own positions,
/// from where sharing started: nothing they are told says how much happens
/// elsewhere in the vault, or happened to the note before.
#[tokio::test]
async fn note_recipients_never_see_the_vaults_sequence_numbers() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Busy").await;
    let (other, n) = (NoteDoc::new(), NoteDoc::new());
    let busy = |alice: &User, i: usize| {
        let u = other.set_text(&format!("draft {i}")).unwrap();
        alice.encrypt_update(&v, "other", &u)
    };
    for i in 0..15 {
        alice.push(&v, vec![busy(&alice, i)]).await.unwrap();
    }
    // The note's own history from before it is shared.
    for i in 0..5 {
        let u = n.set_text(&format!("before {i}")).unwrap();
        alice
            .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
            .await
            .unwrap();
    }
    let ring = share_note(&alice, &v, "n", &carol).await;
    for i in 15..40 {
        alice.push(&v, vec![busy(&alice, i)]).await.unwrap();
    }
    let changes = |since: i64| {
        let carol = &carol;
        let v = &v;
        async move {
            carol
                .api
                .get::<ChangesResponse>(&format!("/vaults/{v}/objects/n/changes?since={since}"))
                .await
        }
    };
    // Nothing since sharing: the snapshot it started with, at 0.
    let ch = changes(0).await;
    assert_eq!((ch.head_seq, ch.next_since), (0, 0));
    assert!(ch.updates.is_empty());
    assert_eq!(ch.snapshots.len(), 1);
    assert_eq!(ch.snapshots[0].covers_seq, 0);

    // The note's updates and its comments' count together, one by one.
    let doc_update = |text: &str| {
        let u = NoteDoc::new().set_text(text).unwrap();
        PushUpdate {
            object_id: "n".into(),
            client_update_id: random_id(),
            payload: ring.encrypt(Purpose::Update, "n", &u).unwrap(),
            signature: None,
            kind: Default::default(),
        }
    };
    alice.push(&v, vec![doc_update("one")]).await.unwrap();
    alice.push(&v, vec![busy(&alice, 40)]).await.unwrap();
    alice
        .push(&v, vec![comment_update(&alice, &v, "n", &ring, "nice")])
        .await
        .unwrap();
    let ch = changes(0).await;
    let seqs: Vec<(String, i64)> = ch
        .updates
        .iter()
        .map(|u| (u.object_id.clone(), u.seq))
        .collect();
    assert_eq!(
        seqs,
        [("n".to_string(), 1), (comments_object("n"), 2)],
        "positions, not the vault's numbers"
    );
    assert_eq!((ch.head_seq, ch.next_since), (2, 2));
    let ch = changes(1).await;
    assert_eq!(ch.updates.len(), 1);
    assert!(ch.snapshots.is_empty(), "nothing it covers is missing");
    // Members still get the vault's numbers.
    let member: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    assert!(member.head_seq > 40);

    // Carol's own pushes are answered in positions too, retries as well.
    let mine = doc_update("two");
    let resp = carol.push(&v, vec![mine.clone()]).await.unwrap();
    assert_eq!((resp.results[0].seq, resp.head_seq), (3, 3));
    let again = carol.push(&v, vec![mine]).await.unwrap();
    assert_eq!(again.results[0].seq, 3);
    let state: ObjectState = carol.api.get(&format!("/vaults/{v}/objects/n")).await;
    assert_eq!(state.head_seq, 3);
    assert_eq!(state.snapshot.as_ref().unwrap().covers_seq, 0);
    assert_eq!(
        state.updates.iter().map(|u| u.seq).collect::<Vec<_>>(),
        [1, 3]
    );
    // An empty push says nothing about the vault to anyone who isn't a member.
    assert_eq!(carol.push(&v, vec![]).await.unwrap().head_seq, 0);

    // A snapshot of a member covers the vault's log; Carol is told how far
    // in the note, without its signature (it signs the vault's number).
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let payload = ring
        .encrypt(Purpose::Snapshot, "n", &NoteDoc::new().encode_state())
        .unwrap();
    let signed = CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq: ch.head_seq,
        signature: Some(notekpr_core::memberlog::sign_snapshot(
            &alice.account,
            &v,
            "n",
            ch.head_seq,
            &payload,
        )),
        payload,
        carries: false,
    };
    let _: SnapshotInfo = alice
        .api
        .post(&format!("/vaults/{v}/objects/n/snapshots"), &signed)
        .await;
    let ch = changes(0).await;
    assert_eq!(ch.snapshots.len(), 1);
    assert_eq!(ch.snapshots[0].id, signed.snapshot_id);
    assert_eq!(ch.snapshots[0].covers_seq, 3);
    assert!(ch.snapshots[0].signature.is_none());
    // It holds the note's updates; comments have no snapshots.
    let seqs: Vec<i64> = ch.updates.iter().map(|u| u.seq).collect();
    assert_eq!(seqs, [2]);
    let ch = changes(2).await;
    assert_eq!(ch.snapshots.len(), 1, "it has the update after 2");
    let ch = changes(3).await;
    assert!(ch.snapshots.is_empty() && ch.updates.is_empty());
    let mine: Snapshot = carol
        .api
        .get(&format!(
            "/vaults/{v}/objects/n/snapshots/{}",
            signed.snapshot_id
        ))
        .await;
    assert_eq!((mine.covers_seq, mine.signature), (3, None));
    let listed: Vec<SnapshotInfo> = carol
        .api
        .get(&format!("/vaults/{v}/objects/n/snapshots"))
        .await;
    assert_eq!(listed[0].covers_seq, 3);
    let listed: Vec<SnapshotInfo> = alice
        .api
        .get(&format!("/vaults/{v}/objects/n/snapshots"))
        .await;
    assert_eq!(listed[0].covers_seq, signed.covers_seq);

    // Carol can't name the vault's numbers: what she stores covers none of
    // the log, and is listed with the others, newest first.
    let mut hers = CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq: 3,
        payload: ring
            .encrypt(Purpose::Snapshot, "n", &NoteDoc::new().encode_state())
            .unwrap(),
        signature: None,
        carries: false,
    };
    let path = format!("/vaults/{v}/objects/n/snapshots");
    assert_eq!(
        carol.api.status(Method::POST, &path, Some(&hers)).await,
        400
    );
    hers.covers_seq = 0;
    let info: SnapshotInfo = carol.api.post(&path, &hers).await;
    assert_eq!(info.covers_seq, 0);
    let listed: Vec<SnapshotInfo> = alice.api.get(&path).await;
    assert_eq!(listed[0].id, hers.snapshot_id);
    assert_eq!(listed[0].covers_seq, 0);
    let ch = changes(0).await;
    assert_eq!(
        ch.snapshots[0].id, signed.snapshot_id,
        "not hers: it covers nothing"
    );

    // Live: the same positions, and nothing of the rest of the vault.
    let mut wc = Ws::connect(&srv.ws, carol.api.token.as_ref().unwrap()).await;
    wc.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: Some(3),
        object_id: Some("n".into()),
    })
    .await;
    let head = wc
        .until(|m| match m {
            ServerMessage::Synced { head_seq, .. } => Some(*head_seq),
            _ => None,
        })
        .await;
    assert_eq!(head, 3);
    alice.push(&v, vec![busy(&alice, 41)]).await.unwrap();
    alice.push(&v, vec![doc_update("three")]).await.unwrap();
    let seq = wc
        .until(|m| match m {
            ServerMessage::Update { update, .. } => Some(update.seq),
            _ => None,
        })
        .await;
    assert_eq!(seq, 4);
    wc.send(&ClientMessage::Push {
        vault_id: v.clone(),
        updates: vec![doc_update("four")],
    })
    .await;
    let acked = wc
        .until(|m| match m {
            ServerMessage::Ack { results, .. } => Some(results[0].seq),
            _ => None,
        })
        .await;
    assert_eq!(acked, 5);
    // A subscription without `since` starts at the note's position too.
    let mut wc2 = Ws::connect(&srv.ws, carol.api.token.as_ref().unwrap()).await;
    wc2.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: None,
        object_id: Some("n".into()),
    })
    .await;
    let head = wc2
        .until(|m| match m {
            ServerMessage::Synced { head_seq, .. } => Some(*head_seq),
            _ => None,
        })
        .await;
    assert_eq!(head, 5);

    // Deleted for good: she loses it, without hearing the vault's number.
    let st = alice
        .api
        .status::<()>(Method::DELETE, &format!("/vaults/{v}/objects/n"), None)
        .await;
    assert_eq!(st, 204);
    wc.until(|m| match m {
        ServerMessage::Purged { .. } => panic!("told the vault's number: {m:?}"),
        ServerMessage::ObjectEvent {
            event: ObjectEventKind::AccessRevoked,
            ..
        } => Some(()),
        _ => None,
    })
    .await;
}

/// Sharing that starts afresh (a new key, once shared with nobody) counts
/// from there: what came between isn't told either.
#[tokio::test]
async fn note_positions_count_from_where_sharing_last_started() {
    use notekpr_core::engine;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Again").await;
    let ring = share_note(&alice, &v, "n", &carol).await;
    let n = NoteDoc::new();
    for i in 0..3 {
        let u = n.set_text(&format!("shared {i}")).unwrap();
        let _ = alice
            .push(
                &v,
                vec![PushUpdate {
                    object_id: "n".into(),
                    client_update_id: random_id(),
                    payload: ring.encrypt(Purpose::Update, "n", &u).unwrap(),
                    signature: None,
                    kind: Default::default(),
                }],
            )
            .await
            .unwrap();
    }
    let ch: ChangesResponse = carol
        .api
        .get(&format!("/vaults/{v}/objects/n/changes?since=0"))
        .await;
    assert_eq!(ch.head_seq, 3);

    // Carol removes it from her list; it is shared with nobody, and then
    // starts again with a fresh key.
    assert_eq!(
        carol
            .api
            .status::<()>(
                Method::DELETE,
                &format!("/vaults/{v}/objects/n/shares/{}", carol.id),
                None
            )
            .await,
        204
    );
    let head: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let (fresh, start) = engine::start_sharing_keyed(
        alice.ring(&v),
        &ring,
        "n",
        &engine::ObjectMeta::titled("Again"),
        &n.encode_state(),
        head.head_seq,
    )
    .unwrap();
    let _: () = alice
        .api
        .put(&format!("/vaults/{v}/objects/n/key"), &start)
        .await;
    let public: PublicUser = carol.public();
    let _: ObjectShareInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n/shares"),
            &AddObjectShareRequest {
                user_id: carol.id.clone(),
                role: Role::Viewer,
                envelope: engine::object_share_envelope(
                    &fresh,
                    "n",
                    &public,
                    &notekpr_core::engine::KemKeys::none(),
                )
                .unwrap(),
                log_entry: None,
                invitation_id: Some(
                    alice
                        .invited_and_accepted(&v, Some("n"), &carol.id, Role::Viewer)
                        .await
                        .unwrap()
                        .0,
                ),
            },
        )
        .await;
    let ch: ChangesResponse = carol
        .api
        .get(&format!("/vaults/{v}/objects/n/changes?since=0"))
        .await;
    assert_eq!(ch.head_seq, 0, "the three from before aren't counted");
    assert_eq!(ch.snapshots.len(), 1);
    assert_eq!(ch.snapshots[0].covers_seq, 0);
}

/// R2: every note can have its own key from the start; sharing it later
/// starts with a fresh key, so recipients never get what was written before.
#[tokio::test]
async fn notes_have_own_keys_and_recipients_never_get_the_history_before_sharing() {
    use notekpr_core::engine;
    use notekpr_core::keys::FIRST_DOC_EPOCH;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Home").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();

    // An editor gives a new note its own (private) key: no snapshot needed.
    let (doc, req) = engine::new_document_key(bob.ring(&v), "n", "Plans").unwrap();
    assert!(req.private);
    put_key(&bob, &v, "n", &req).await.unwrap();
    let note = NoteDoc::new();
    let first = note.set_text("private plans").unwrap();
    let under_doc = PushUpdate {
        object_id: "n".into(),
        client_update_id: random_id(),
        payload: doc.encrypt(Purpose::Update, "n", &first).unwrap(),
        signature: None,
        kind: Default::default(),
    };
    let resp = bob.push(&v, vec![under_doc]).await.unwrap();
    assert_eq!(resp.results.len(), 1);
    // Content under the vault key is refused now.
    let stale = bob.encrypt_update(&v, "n", &NoteDoc::new().set_text("x").unwrap());
    assert_eq!(
        bob.push(&v, vec![stale]).await.unwrap().rejected[0].code,
        REJECT_STALE_KEY
    );
    let vk: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    assert!(vk.objects.iter().any(|e| e.object_id == "n"));
    assert_eq!(vk.shared, Some(vec![]), "a private key is not a share");

    // Nobody can be added before sharing starts with a fresh key.
    let carol_pub: PublicUser = carol.public();
    let early = engine::object_share_envelope(
        &doc,
        "n",
        &carol_pub,
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let add = |env: KeyEnvelope, invitation_id: Option<String>| AddObjectShareRequest {
        user_id: carol.id.clone(),
        role: Role::Viewer,
        envelope: env,
        log_entry: None,
        invitation_id,
    };
    let st = alice
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/objects/n/shares"),
            Some(&add(early, None)),
        )
        .await;
    assert_eq!(st, 409);

    // Only the owner starts sharing: a fresh epoch, no chain link, a snapshot.
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let covers = ch.head_seq;
    let (shared, start) = engine::start_sharing_keyed(
        alice.ring(&v),
        &doc,
        "n",
        &engine::ObjectMeta::titled("Plans"),
        &note.encode_state(),
        covers,
    )
    .unwrap();
    assert_eq!(start.epoch, FIRST_DOC_EPOCH + 1);
    assert!(start.chain_link.is_none());
    assert_eq!(put_key(&bob, &v, "n", &start).await.unwrap_err(), 403);
    put_key(&alice, &v, "n", &start).await.unwrap();
    let env = engine::object_share_envelope(
        &shared,
        "n",
        &carol_pub,
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let (invitation, _) = note_invitation_accepted(&alice, &v, "n", &carol, Role::Viewer).await;
    let _: ObjectShareInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n/shares"),
            &add(env, Some(invitation)),
        )
        .await;
    let vk: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    assert_eq!(vk.shared, Some(vec!["n".to_string()]));

    // Carol gets the key and content from the share on — never the earlier
    // key, nor anything encrypted with it.
    let keys: ObjectKeysResponse = carol.api.get(&format!("/vaults/{v}/objects/n/keys")).await;
    assert!(
        keys.envelopes
            .iter()
            .all(|e| e.epoch == FIRST_DOC_EPOCH + 1)
    );
    assert!(keys.chain.iter().all(|c| c.epoch > FIRST_DOC_EPOCH + 1));
    let ring =
        engine::object_keyring_for_recipient(&carol.account, &carol.id, &v, &keys, None).unwrap();
    assert!(ring.get(FIRST_DOC_EPOCH).is_none());
    let ch: ChangesResponse = carol
        .api
        .get(&format!("/vaults/{v}/objects/n/changes?since=0"))
        .await;
    let epochs: Vec<u32> = ch
        .updates
        .iter()
        .map(|u| notekpr_core::crypto::sym_epoch(&u.payload).unwrap())
        .chain(
            ch.snapshots
                .iter()
                .map(|s| notekpr_core::crypto::sym_epoch(&s.payload).unwrap()),
        )
        .collect();
    assert!(!epochs.is_empty());
    assert!(epochs.iter().all(|&e| e > FIRST_DOC_EPOCH), "{epochs:x?}");
    let n = NoteDoc::new();
    for s in &ch.snapshots {
        n.apply_update(&ring.decrypt(Purpose::Snapshot, "n", &s.payload).unwrap())
            .unwrap();
    }
    assert_eq!(n.text(), "private plans");

    // An older note under the vault key gets a private key with a snapshot.
    let old = NoteDoc::new();
    let u = old.set_text("old note").unwrap();
    bob.push(&v, vec![bob.encrypt_update(&v, "m", &u)])
        .await
        .unwrap();
    let (_, no_snapshot) = engine::new_document_key(bob.ring(&v), "m", "Old").unwrap();
    assert_eq!(put_key(&bob, &v, "m", &no_snapshot).await.unwrap_err(), 400);
    let ch: ChangesResponse = bob.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let (_, adopt) =
        engine::adopt_document_key(bob.ring(&v), "m", "Old", &old.encode_state(), ch.head_seq)
            .unwrap();
    put_key(&bob, &v, "m", &adopt).await.unwrap();

    // Rotating the vault key must rotate every note's key with it.
    let st = alice
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/keys/rotate"),
            Some(
                &engine::rotate(
                    &mut alice.ring(&v).clone(),
                    &alice
                        .api
                        .get::<Vec<MemberInfo>>(&format!("/vaults/{v}/members"))
                        .await,
                    &VaultMeta::named("Home"),
                    &notekpr_core::engine::KemKeys::none(),
                )
                .unwrap(),
            ),
        )
        .await;
    assert_eq!(st, 409);
    alice.rotate(&v).await;
    let vk: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    let n_epochs: Vec<u32> = vk
        .objects
        .iter()
        .filter(|e| e.object_id == "n")
        .map(|e| e.epoch)
        .collect();
    assert!(n_epochs.contains(&(FIRST_DOC_EPOCH + 2)));
}

/// R2: a vault member can reload one note's keys alone (after it got or
/// rotated its key) instead of every note's; recipients get only theirs.
#[tokio::test]
async fn members_reload_one_notes_keys() {
    use notekpr_core::engine;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Home").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();
    let (doc, req) = engine::new_document_key(bob.ring(&v), "n", "Plans").unwrap();
    put_key(&bob, &v, "n", &req).await.unwrap();

    let r: ObjectKeysResponse = alice.api.get(&format!("/vaults/{v}/objects/n/keys")).await;
    assert_eq!(r.shared, Some(false));
    assert!(
        r.envelopes.is_empty(),
        "members hold no envelope of their own"
    );
    let ring = engine::object_keyring_for_member(alice.ring(&v), &r).unwrap();
    assert_eq!(ring.current().unwrap().1.0, doc.current().unwrap().1.0);

    // Once shared, a recipient gets no member keys.
    let carol = new_user(&srv.base, "carol").await;
    let note = NoteDoc::new();
    let state = note.encode_state();
    let head: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let (doc2, start) = engine::start_sharing_keyed(
        alice.ring(&v),
        &ring,
        "n",
        &engine::ObjectMeta::titled("Plans"),
        &state,
        head.head_seq,
    )
    .unwrap();
    put_key(&alice, &v, "n", &start).await.unwrap();
    let carol_pub: PublicUser = carol.public();
    let _: ObjectShareInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n/shares"),
            &AddObjectShareRequest {
                user_id: carol.id.clone(),
                role: Role::Viewer,
                envelope: engine::object_share_envelope(
                    &doc2,
                    "n",
                    &carol_pub,
                    &notekpr_core::engine::KemKeys::none(),
                )
                .unwrap(),
                log_entry: None,
                invitation_id: Some(
                    alice
                        .invited_and_accepted(&v, Some("n"), &carol.id, Role::Viewer)
                        .await
                        .unwrap()
                        .0,
                ),
            },
        )
        .await;
    let r: ObjectKeysResponse = alice.api.get(&format!("/vaults/{v}/objects/n/keys")).await;
    assert_eq!(r.shared, Some(true));
    assert_eq!(
        engine::object_keyring_for_member(alice.ring(&v), &r)
            .unwrap()
            .current_epoch(),
        doc2.current_epoch()
    );
    let r: ObjectKeysResponse = carol.api.get(&format!("/vaults/{v}/objects/n/keys")).await;
    assert!(r.member_envelopes.is_empty() && r.shared.is_none());
}
