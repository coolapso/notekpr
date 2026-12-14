//! End-to-end tests of the server API with real client-side cryptography.

use crate::common::*;
use notekpr_core::crypto::Purpose;
use notekpr_core::doc::{EntryKind, IndexDoc, NoteDoc};
use notekpr_core::keys::{self, DeviceKey};
use notekpr_core::protocol::*;
use notekpr_core::random_id;
use reqwest::Method;

#[tokio::test]
async fn private_vaults_are_isolated_and_sharing_works() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;

    let v = alice.create_vault("Alice private").await;
    let index = IndexDoc::new();
    let note = NoteDoc::new();
    let u1 = index
        .create("n1", "Ideas/First.md", EntryKind::Note, 1)
        .unwrap();
    let u2 = note.set_text("# Hello\nsecret plan").unwrap();
    alice
        .push(
            &v,
            vec![
                alice.encrypt_update(&v, INDEX_OBJECT_ID, &u1),
                alice.encrypt_update(&v, "n1", &u2),
            ],
        )
        .await
        .unwrap();

    // Bob cannot see, read or write Alice's private vault.
    let bobs: Vec<VaultInfo> = bob.api.get("/vaults").await;
    assert!(bobs.is_empty());
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/vaults/{v}"), None)
            .await,
        404
    );
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/vaults/{v}/changes?since=0"), None)
            .await,
        404
    );
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/vaults/{v}/keys"), None)
            .await,
        404
    );
    assert!(bob.load_keys(&v).await.is_err());
    let forged = PushRequest {
        updates: vec![PushUpdate {
            object_id: "n1".into(),
            client_update_id: random_id(),
            payload: vec![1; 64],
            signature: None,
            kind: Default::default(),
        }],
    };
    assert_eq!(
        bob.api
            .status(Method::POST, &format!("/vaults/{v}/updates"), Some(&forged))
            .await,
        404
    );

    // The server only holds ciphertext.
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    for u in &ch.updates {
        assert!(!String::from_utf8_lossy(&u.payload).contains("secret plan"));
        assert!(!String::from_utf8_lossy(&u.payload).contains("First"));
    }
    let info: VaultInfo = alice.api.get(&format!("/vaults/{v}")).await;
    assert!(!String::from_utf8_lossy(&info.encrypted_meta).contains("Alice private"));

    // Share with Bob as editor.
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    let bobs: Vec<VaultInfo> = bob.api.get("/vaults").await;
    assert_eq!(bobs.len(), 1);
    assert_eq!(bobs[0].role, Role::Editor);
    bob.load_keys(&v).await.unwrap();
    let meta = bob.ring(&v).decrypt_meta(&bobs[0].encrypted_meta).unwrap();
    assert!(String::from_utf8(meta).unwrap().contains("Alice private"));
    let (bidx, bnotes) = bob.read_vault(&v).await;
    assert_eq!(bidx.get("n1").unwrap().path, "Ideas/First.md");
    assert_eq!(bnotes["n1"].text(), "# Hello\nsecret plan");

    // Concurrent edits from both sides merge without loss.
    let bob_note = NoteDoc::from_updates([u2.as_slice()]).unwrap();
    let ua = note.set_text("# Hello\nsecret plan\nalice line").unwrap();
    let ub = bob_note.set_text("# Hello world\nsecret plan").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n1", &ua)])
        .await
        .unwrap();
    bob.push(&v, vec![bob.encrypt_update(&v, "n1", &ub)])
        .await
        .unwrap();
    let (_, an) = alice.read_vault(&v).await;
    let (_, bn) = bob.read_vault(&v).await;
    assert_eq!(an["n1"].text(), "# Hello world\nsecret plan\nalice line");
    assert_eq!(an["n1"].text(), bn["n1"].text());

    // Members list shows both, with keys.
    let members: Vec<MemberInfo> = alice.api.get(&format!("/vaults/{v}/members")).await;
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|m| m.has_current_key));

    // Bob (editor) cannot manage members or delete the vault.
    let carol = new_user(&srv.base, "carol").await;
    assert_eq!(
        bob.share(&v, &carol.id, Role::Viewer).await.unwrap_err().0,
        403
    );
    assert_eq!(
        bob.api
            .status::<()>(Method::DELETE, &format!("/vaults/{v}"), None)
            .await,
        403
    );
}

#[tokio::test]
async fn viewers_are_read_only_and_revocation_rotates_keys() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let mut carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Family").await;
    let note = NoteDoc::new();
    let u = note.set_text("before rotation").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
        .await
        .unwrap();
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    alice.share(&v, &carol.id, Role::Viewer).await.unwrap();
    carol.load_keys(&v).await.unwrap();
    bob.load_keys(&v).await.unwrap();

    // Viewer: can read, cannot write, snapshot, upload or purge.
    let (_, n) = carol.read_vault(&v).await;
    assert_eq!(n["n"].text(), "before rotation");
    let w = carol.encrypt_update(&v, "n", &u);
    assert_eq!(carol.push(&v, vec![w]).await.unwrap_err().0, 403);
    let snap = CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq: 1,
        payload: vec![1; 50],
        signature: None,
        carries: false,
    };
    assert_eq!(
        carol
            .api
            .status(
                Method::POST,
                &format!("/vaults/{v}/objects/n/snapshots"),
                Some(&snap)
            )
            .await,
        403
    );
    let st = carol
        .api
        .raw()
        .put(format!("{}/vaults/{v}/attachments/a1", srv.base))
        .bearer_auth(carol.api.token.clone().unwrap())
        .body(vec![1u8; 10])
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(st.as_u16(), 403);
    assert_eq!(
        carol
            .api
            .status::<()>(Method::DELETE, &format!("/vaults/{v}/objects/n"), None)
            .await,
        403
    );

    // Remove Bob, with a new key: Bob loses access; Carol can read old and
    // new content.
    assert_eq!(alice.remove(&v, &bob.id).await, 204);
    let u2 = note.set_text("after rotation").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u2)])
        .await
        .unwrap();
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/vaults/{v}/changes?since=0"), None)
            .await,
        404
    );
    assert!(bob.load_keys(&v).await.is_err());

    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let last = ch.updates.last().unwrap();
    assert_eq!(notekpr_core::crypto::sym_epoch(&last.payload).unwrap(), 2);
    // Bob's old keyring (epoch 1) cannot decrypt post-rotation content even if he obtained it.
    assert!(
        bob.ring(&v)
            .decrypt(Purpose::Update, "n", &last.payload)
            .is_err()
    );

    carol.load_keys(&v).await.unwrap();
    assert_eq!(carol.ring(&v).epochs().collect::<Vec<_>>(), vec![1, 2]);
    let (_, n) = carol.read_vault(&v).await;
    assert_eq!(n["n"].text(), "after rotation");

    // A member added after rotation still reads history through the key chain.
    let mut dave = new_user(&srv.base, "dave").await;
    alice.share(&v, &dave.id, Role::Viewer).await.unwrap();
    dave.load_keys(&v).await.unwrap();
    assert_eq!(dave.ring(&v).epochs().collect::<Vec<_>>(), vec![1, 2]);
    let (_, n) = dave.read_vault(&v).await;
    assert_eq!(n["n"].text(), "after rotation");

    // Rotation must include exactly the current members.
    let st = alice
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/keys/rotate"),
            Some(&RotateKeysRequest {
                new_epoch: 3,
                chain_link: vec![1; 60],
                encrypted_meta: vec![1; 60],
                envelopes: vec![],
                objects: vec![],
                log_entry: None,
                without: vec![],
            }),
        )
        .await;
    assert_eq!(st, 409);
}

#[tokio::test]
async fn pushes_are_idempotent_and_snapshots_compact() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Log").await;
    let note = NoteDoc::new();
    let mut pushed = vec![];
    for i in 0..3 {
        let u = note.set_text(&format!("version {i}")).unwrap();
        let p = alice.encrypt_update(&v, "n", &u);
        pushed.push(p.clone());
        alice.push(&v, vec![p]).await.unwrap();
    }
    // Retrying the same update returns the same sequence number.
    let again = alice.push(&v, vec![pushed[1].clone()]).await.unwrap();
    assert_eq!(again.results[0].seq, 2);
    assert_eq!(again.head_seq, 3);

    // First snapshot covers seq 3; nothing is pruned yet (one generation kept).
    let s1 = alice
        .ring(&v)
        .encrypt(Purpose::Snapshot, "n", &note.encode_state())
        .unwrap();
    let _: SnapshotInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n/snapshots"),
            &CreateSnapshotRequest {
                snapshot_id: random_id(),
                covers_seq: 3,
                payload: s1,
                signature: None,
                carries: false,
            },
        )
        .await;
    let u = note.set_text("version 3").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
        .await
        .unwrap();
    let s2 = alice
        .ring(&v)
        .encrypt(Purpose::Snapshot, "n", &note.encode_state())
        .unwrap();
    let _: SnapshotInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n/snapshots"),
            &CreateSnapshotRequest {
                snapshot_id: random_id(),
                covers_seq: 4,
                payload: s2,
                signature: None,
                carries: false,
            },
        )
        .await;
    let u = note.set_text("version 4").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
        .await
        .unwrap();

    // Catch-up from scratch: latest snapshot + updates after it.
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    assert_eq!(ch.snapshots.len(), 1);
    assert_eq!(ch.snapshots[0].covers_seq, 4);
    assert_eq!(
        ch.updates.iter().map(|u| u.seq).collect::<Vec<_>>(),
        vec![5]
    );
    let (_, notes) = decode_changes(alice.ring(&v), &[ch]);
    assert_eq!(notes["n"].text(), "version 4");

    // Catch-up from seq 4 needs no snapshot.
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=4")).await;
    assert!(ch.snapshots.is_empty());
    assert_eq!(ch.updates.len(), 1);

    // History lists both revisions, and each can be decrypted.
    let hist: Vec<SnapshotInfo> = alice
        .api
        .get(&format!("/vaults/{v}/objects/n/snapshots"))
        .await;
    assert_eq!(hist.len(), 2);
    let old: Snapshot = alice
        .api
        .get(&format!("/vaults/{v}/objects/n/snapshots/{}", hist[1].id))
        .await;
    let doc = NoteDoc::from_updates([alice
        .ring(&v)
        .decrypt(Purpose::Snapshot, "n", &old.payload)
        .unwrap()
        .as_slice()])
    .unwrap();
    assert_eq!(doc.text(), "version 2");

    // Pagination yields the same result.
    let mut pages = vec![];
    let mut since = 0;
    let mut first = true;
    loop {
        let ch: ChangesResponse = alice
            .api
            .get(&format!(
                "/vaults/{v}/changes?since={since}&limit=1&snapshots={first}"
            ))
            .await;
        first = false;
        since = ch.next_since;
        let more = ch.has_more;
        pages.push(ch);
        if !more {
            break;
        }
    }
    let (_, notes) = decode_changes(alice.ring(&v), &pages);
    assert_eq!(notes["n"].text(), "version 4");

    // Purge removes data; further writes to the object are rejected.
    assert_eq!(
        alice
            .api
            .status::<()>(Method::DELETE, &format!("/vaults/{v}/objects/n"), None)
            .await,
        204
    );
    let u = note.set_text("zombie").unwrap();
    let resp = alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
        .await
        .unwrap();
    assert!(resp.results.is_empty());
    assert_eq!(resp.rejected[0].code, REJECT_PURGED);
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=5")).await;
    assert_eq!(
        ch.purged,
        vec![PurgedObject {
            object_id: "n".into(),
            seq: 6
        }]
    );
}

#[tokio::test]
async fn websocket_live_sync_acks_and_presence() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Live").await;
    let note = NoteDoc::new();
    let u0 = note.set_text("start").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u0)])
        .await
        .unwrap();
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();

    let mut wa = Ws::connect(&srv.ws, alice.api.token.as_ref().unwrap()).await;
    let mut wb = Ws::connect(&srv.ws, bob.api.token.as_ref().unwrap()).await;
    wa.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: None,
        object_id: None,
    })
    .await;
    wb.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: Some(0),
        object_id: None,
    })
    .await;
    let head = wa
        .until(|m| match m {
            ServerMessage::Synced { head_seq, .. } => Some(*head_seq),
            _ => None,
        })
        .await;
    assert_eq!(head, 1);
    // Bob catches up from 0 and reconstructs the note.
    let pages = wb
        .until(|m| match m {
            ServerMessage::Changes { changes, .. } => Some(changes.clone()),
            _ => None,
        })
        .await;
    let (_, n) = decode_changes(bob.ring(&v), &[pages]);
    assert_eq!(n["n"].text(), "start");
    wb.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;

    // Alice pushes over the socket: she gets an ack, Bob gets the update.
    let bob_doc = NoteDoc::from_updates([u0.as_slice()]).unwrap();
    let u1 = note.set_text("start + alice").unwrap();
    let p = alice.encrypt_update(&v, "n", &u1);
    let cid = p.client_update_id.clone();
    wa.send(&ClientMessage::Push {
        vault_id: v.clone(),
        updates: vec![p.clone()],
    })
    .await;
    let ack = wa
        .until(|m| match m {
            ServerMessage::Ack { results, .. } => Some(results.clone()),
            _ => None,
        })
        .await;
    assert_eq!(
        ack,
        vec![PushResult {
            client_update_id: cid.clone(),
            seq: 2
        }]
    );
    let up = wb
        .until(|m| match m {
            ServerMessage::Update { update, .. } => Some(update.clone()),
            _ => None,
        })
        .await;
    assert_eq!(up.seq, 2);
    assert_eq!(up.author_id, alice.id);
    bob_doc
        .apply_update(
            &bob.ring(&v)
                .decrypt(Purpose::Update, "n", &up.payload)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(bob_doc.text(), "start + alice");

    // A retried push is acked directly and not re-broadcast.
    wa.send(&ClientMessage::Push {
        vault_id: v.clone(),
        updates: vec![p],
    })
    .await;
    let ack = wa
        .until(|m| match m {
            ServerMessage::Ack { results, .. } => Some(results.clone()),
            _ => None,
        })
        .await;
    assert_eq!(ack[0].seq, 2);
    wb.expect_silence(300).await;

    // Presence is relayed to others only.
    wb.send(&ClientMessage::Awareness {
        vault_id: v.clone(),
        object_id: "n".into(),
        payload: vec![9, 9, 9],
    })
    .await;
    let (from, payload) = wa
        .until(|m| match m {
            ServerMessage::Awareness {
                from_user, payload, ..
            } => Some((from_user.clone(), payload.clone())),
            _ => None,
        })
        .await;
    assert_eq!(from, bob.id);
    assert_eq!(payload, vec![9, 9, 9]);

    // Revoking Bob drops his subscription immediately.
    assert_eq!(alice.remove(&v, &bob.id).await, 204);
    wb.until(|m| {
        matches!(
            m,
            ServerMessage::VaultEvent {
                event: VaultEventKind::AccessRevoked,
                ..
            }
        )
        .then_some(())
    })
    .await;
    let u2 = note.set_text("after bob left").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u2)])
        .await
        .unwrap();
    loop {
        match tokio::time::timeout(std::time::Duration::from_millis(300), wb.recv()).await {
            Err(_) => break,
            Ok(ServerMessage::Update { .. }) => panic!("revoked member received an update"),
            Ok(_) => {}
        }
    }
    // Unauthenticated sockets are rejected.
    let (mut raw, _) = tokio_tungstenite::connect_async(&srv.ws).await.unwrap();
    use futures::SinkExt;
    raw.send(tokio_tungstenite::tungstenite::Message::Text(
        r#"{"type":"auth","token":"nope"}"#.into(),
    ))
    .await
    .unwrap();
    use futures::StreamExt;
    let m = raw.next().await.unwrap().unwrap();
    assert!(m.to_text().unwrap().contains("unauthorized"));
}

#[tokio::test]
async fn live_connections_are_told_when_the_server_restarts() {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
    let token = alice.api.token.clone().unwrap();
    let mut ws = Ws::connect(&srv.ws, &token).await;
    async fn close_code(ws: &mut Ws) -> Option<u16> {
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(5), ws.stream.next())
                .await
                .expect("no close within 5 s")
            {
                Some(Ok(Message::Close(f))) => return f.map(|f| f.code.into()),
                Some(Ok(_)) => continue,
                _ => return None,
            }
        }
    }
    // Shutting down waits until every connection was told.
    srv.state
        .close_connections(std::time::Duration::from_secs(3))
        .await;
    assert_eq!(srv.state.hub.connection_count(), 0);
    assert_eq!(close_code(&mut ws).await, Some(CLOSE_RESTARTING));
    // Someone connecting meanwhile hears the same right away.
    let mut late = Ws::connect(&srv.ws, &token).await;
    assert_eq!(close_code(&mut late).await, Some(CLOSE_RESTARTING));
}

#[tokio::test]
async fn the_next_version_takes_over_without_losing_a_change() {
    use futures::StreamExt;
    use notekpr_server::writer::Role;
    use tokio_tungstenite::tungstenite::Message;
    async fn close_code(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Option<u16> {
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
                .await
                .expect("no close within 5 s")
            {
                Some(Ok(Message::Close(f))) => return f.map(|f| f.code.into()),
                Some(Ok(_)) => continue,
                _ => return None,
            }
        }
    }
    let root = |base: &str| base.trim_end_matches("/api/v1").to_string();
    let http = reqwest::Client::new();
    let ready = |base: &str| {
        let url = format!("{}/readyz", root(base));
        let http = http.clone();
        async move { http.get(url).send().await.unwrap().status().as_u16() }
    };

    let old = start().await;
    let mut alice = new_user(&old.base, "alice").await;
    let v = alice.create_vault("Home").await;
    let note = NoteDoc::new();
    let u = note.set_text("before the update").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
        .await
        .unwrap();
    let token = alice.api.token.clone().unwrap();
    let mut live = Ws::connect(&old.ws, &token).await;

    // The next version starts beside it: ready, it reads, and holds
    // changes and live connections until it writes.
    let new = start_next(&old).await;
    assert_eq!(new.state.write_lock.role(), Role::Waiting);
    assert_eq!(ready(&new.base).await, 200);
    let on_new = Api {
        base: new.base.clone(),
        ..alice.api.clone()
    };
    assert_eq!(
        on_new
            .status::<()>(reqwest::Method::GET, &format!("/vaults/{v}"), None)
            .await,
        200
    );
    let push = format!("/vaults/{v}/updates");
    let u = note.set_text("during the update").unwrap();
    let held = tokio::spawn({
        let (api, push) = (on_new.clone(), push.clone());
        let body = PushRequest {
            updates: vec![alice.encrypt_update(&v, "n", &u)],
        };
        async move {
            api.call::<_, PushResponse>(reqwest::Method::POST, &push, Some(&body))
                .await
        }
    });
    let held_ws = tokio::spawn({
        let (url, token) = (new.ws.clone(), token.clone());
        async move { Ws::connect(&url, &token).await }
    });
    // An administrator changes a setting on the old one meanwhile.
    let retention = old.state.instance.settings().snapshot_retention + 1;
    old.set(InstanceSettingsUpdate {
        snapshot_retention: Some(retention),
        ..Default::default()
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!held.is_finished() && !held_ws.is_finished());

    // The old one stops: it hands over, and its live connections hear it's
    // a restart.
    old.state.hand_off().await;
    assert_eq!(close_code(&mut live.stream).await, Some(CLOSE_RESTARTING));
    let pushed = held.await.unwrap().unwrap();
    let mut ws = held_ws.await.unwrap();
    assert_eq!(new.state.write_lock.role(), Role::Writer);
    assert_eq!(
        new.state.instance.settings().snapshot_retention,
        retention,
        "read again when taking over"
    );

    // What still reaches the old one: reads, and changes are told to try
    // again in a moment; live connections hear it's a restart.
    assert_eq!(ready(&old.base).await, 503);
    assert_eq!(
        alice
            .api
            .status::<()>(reqwest::Method::GET, &format!("/vaults/{v}"), None)
            .await,
        200
    );
    let u = NoteDoc::new().set_text("too late for the old one").unwrap();
    let refused = alice
        .api
        .req(reqwest::Method::POST, &push)
        .json(&PushRequest {
            updates: vec![alice.encrypt_update(&v, "m", &u)],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status().as_u16(), 503);
    assert_eq!(refused.headers()["retry-after"], "1");
    let body: ApiError = refused.json().await.unwrap();
    assert_eq!(body.error, ERROR_RESTARTING);
    let (mut late, _) = tokio_tungstenite::connect_async(&old.ws).await.unwrap();
    assert_eq!(close_code(&mut late).await, Some(CLOSE_RESTARTING));

    // The new one has every change, in order, and goes on live.
    ws.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: Some(0),
        object_id: None,
    })
    .await;
    let mut seqs = Vec::new();
    ws.until(|m| match m {
        ServerMessage::Changes { changes, .. } => {
            seqs.extend(changes.updates.iter().map(|u| u.seq));
            None
        }
        ServerMessage::Synced { .. } => Some(()),
        _ => None,
    })
    .await;
    assert_eq!(seqs, (1..=pushed.head_seq).collect::<Vec<_>>());
    let u = note.set_text("after the update").unwrap();
    let after: PushResponse = on_new
        .post(
            &push,
            &PushRequest {
                updates: vec![alice.encrypt_update(&v, "n", &u)],
            },
        )
        .await;
    assert_eq!(after.head_seq, pushed.head_seq + 1);
    let seq = ws
        .until(|m| match m {
            ServerMessage::Update { update, .. } => Some(update.seq),
            _ => None,
        })
        .await;
    assert_eq!(seq, after.head_seq);
    alice.api.base = new.base.clone();
    let (_, notes) = alice.read_vault(&v).await;
    assert_eq!(notes["n"].text(), "after the update");
}

#[tokio::test]
async fn device_enrollment_and_recovery() {
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
    // A second browser signs in (new session) and registers a pending device.
    let (api2, _) = dev_login(&srv.base, "alice").await;
    let dev2 = DeviceKey::generate();
    let dev2_id = random_id();
    let _: () = api2
        .post(
            "/devices",
            &DeviceRegistration {
                device_id: dev2_id.clone(),
                name: "laptop".into(),
                enc_public: dev2.public.to_vec(),
                kem_public: None,
            },
        )
        .await;
    assert_eq!(
        api2.status::<()>(Method::GET, &format!("/devices/{dev2_id}/envelope"), None)
            .await,
        409
    );

    // Both devices display the same verification code.
    let devices: Vec<DeviceInfo> = alice.api.get("/devices").await;
    let pending = devices.iter().find(|d| d.id == dev2_id).unwrap();
    assert_eq!(pending.status, DeviceStatus::Pending);
    let shown_on_old = keys::device_verification_code(
        &alice.id,
        &pending.id,
        pending.enc_public.as_slice().try_into().unwrap(),
        None,
        &alice.account.public(),
    );
    // The new device computes it from the published account key.
    let me: MeResponse = api2.get("/me").await;
    let published = me.account_key.unwrap().verify().unwrap();
    assert_eq!(
        shown_on_old,
        keys::device_verification_code(&alice.id, &dev2_id, &dev2.public, None, &published)
    );

    // A session without the account secret cannot activate a device.
    let bogus = notekpr_core::keys::AccountSecret::generate();
    let bad = ActivateDeviceRequest {
        account_envelope: vec![1; 100],
        signature: bogus
            .sign_device_approval(&alice.id, &dev2_id, &dev2.public)
            .to_vec(),
        pq_signature: None,
    };
    assert_eq!(
        api2.status(
            Method::POST,
            &format!("/devices/{dev2_id}/activate"),
            Some(&bad)
        )
        .await,
        403
    );

    // The existing device approves.
    let req = ActivateDeviceRequest {
        account_envelope: keys::wrap_account_for_device(
            &alice.account,
            notekpr_core::keys::Recipient::X25519(&dev2.public),
            &alice.id,
            &dev2_id,
        )
        .unwrap(),
        signature: alice
            .account
            .sign_device_approval(&alice.id, &dev2_id, &dev2.public)
            .to_vec(),
        pq_signature: None,
    };
    let _: () = alice
        .api
        .post(&format!("/devices/{dev2_id}/activate"), &req)
        .await;
    let env: DeviceEnvelope = api2.get(&format!("/devices/{dev2_id}/envelope")).await;
    let acct = dev2
        .unwrap_account(&env.account_envelope, &alice.id, &dev2_id)
        .unwrap();
    assert_eq!(acct.public(), alice.account.public());

    // Device loss: a third device recovers with the recovery key alone.
    let (api3, _) = dev_login(&srv.base, "alice").await;
    let rec: RecoveryEnvelope = api3.get("/me/recovery").await;
    let shown = alice.recovery.to_display();
    let rk = notekpr_core::keys::RecoveryKey::parse(&shown).unwrap();
    let recovered = rk
        .unwrap_account(&rec.recovery_envelope, &alice.id)
        .unwrap();
    assert_eq!(recovered.public(), alice.account.public());
    let dev3 = DeviceKey::generate();
    let dev3_id = random_id();
    let _: () = api3
        .post(
            "/devices",
            &DeviceRegistration {
                device_id: dev3_id.clone(),
                name: "new phone".into(),
                enc_public: dev3.public.to_vec(),
                kem_public: None,
            },
        )
        .await;
    let req = ActivateDeviceRequest {
        account_envelope: keys::wrap_account_for_device(
            &recovered,
            notekpr_core::keys::Recipient::X25519(&dev3.public),
            &alice.id,
            &dev3_id,
        )
        .unwrap(),
        signature: recovered
            .sign_device_approval(&alice.id, &dev3_id, &dev3.public)
            .to_vec(),
        pq_signature: None,
    };
    let _: () = api3
        .post(&format!("/devices/{dev3_id}/activate"), &req)
        .await;

    // Removing a device revokes its sessions.
    assert_eq!(
        alice
            .api
            .status::<()>(Method::DELETE, &format!("/devices/{dev2_id}"), None)
            .await,
        204
    );
    assert_eq!(api2.status::<()>(Method::GET, "/me", None).await, 401);
    assert_eq!(api3.status::<()>(Method::GET, "/me", None).await, 200);
    // ...and says so explicitly, so clients can tell it from any other 404
    // before they forget the device's keys.
    let r = api3
        .req(Method::GET, &format!("/devices/{dev2_id}/envelope"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 404);
    let body: ApiError = r.json().await.unwrap();
    assert_eq!(body.error, "device_revoked");

    // Rotating the recovery key requires an account signature.
    let new_rk = notekpr_core::keys::RecoveryKey::generate();
    let env = new_rk.wrap_account(&alice.account, &alice.id);
    let bad = RecoveryUpdate {
        recovery_envelope: env.clone(),
        signature: vec![0; 64],
        version: None,
        pq_signature: None,
    };
    assert_eq!(
        alice
            .api
            .status(Method::PUT, "/me/recovery", Some(&bad))
            .await,
        403
    );
    let good = RecoveryUpdate {
        signature: alice.account.sign_recovery_update(&alice.id, &env).to_vec(),
        recovery_envelope: env.clone(),
        version: None,
        pq_signature: None,
    };
    let put = |u: &RecoveryUpdate| {
        let (api, u) = (&alice.api, u.clone());
        async move { api.status(Method::PUT, "/me/recovery", Some(&u)).await }
    };
    assert_eq!(put(&good).await, 204);
    // Versioned updates only go forward [S-L8]: once one is stored, neither
    // an older nor an unversioned (replayed) update replaces it.
    let (_, v10) = notekpr_core::engine::rotate_recovery(&alice.account, &alice.id, 10, false);
    let mut forged = v10.clone();
    forged.version = Some(11);
    assert_eq!(put(&forged).await, 403, "the version is signed");
    assert_eq!(put(&v10).await, 204);
    assert_eq!(put(&v10).await, 409, "replayed");
    let (_, v5) = notekpr_core::engine::rotate_recovery(&alice.account, &alice.id, 5, false);
    assert_eq!(put(&v5).await, 409, "older");
    assert_eq!(put(&good).await, 409, "unversioned, after a versioned one");
    let (_, v11) = notekpr_core::engine::rotate_recovery(&alice.account, &alice.id, 11, false);
    assert_eq!(put(&v11).await, 204);
}

#[tokio::test]
async fn device_authorization_grant_for_cli() {
    let srv = start().await;
    let alice = new_user(&srv.base, "alice").await;
    let http = reqwest::Client::new();
    let da: DeviceAuthorizationResponse = http
        .post(format!("{}/oauth/device_authorization", srv.base))
        .form(&[("client_id", "notekpr-cli"), ("client_name", "test laptop")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let poll = || async {
        http.post(format!("{}/oauth/token", srv.base))
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", da.device_code.as_str()),
            ])
            .send()
            .await
            .unwrap()
    };
    let r = poll().await;
    assert_eq!(r.status().as_u16(), 400);
    assert_eq!(
        r.json::<OAuthError>().await.unwrap().error,
        "authorization_pending"
    );
    let r = poll().await;
    assert_eq!(r.json::<OAuthError>().await.unwrap().error, "slow_down");

    let look: DeviceCodeLookup = alice
        .api
        .get(&format!(
            "/oauth/device?user_code={}",
            da.user_code.to_lowercase()
        ))
        .await;
    assert_eq!(look.client_name, "test laptop");
    // Where the code was asked for, to spot one sent by someone else.
    assert_eq!(look.requested_from.as_deref(), Some("127.0.0.1"));
    let _: () = alice
        .api
        .post(
            "/oauth/device/decision",
            &DeviceCodeDecision {
                user_code: da.user_code.clone(),
                approve: true,
            },
        )
        .await;
    let tok: TokenResponse = poll().await.json().await.unwrap();
    let mut cli = Api::new(&srv.base);
    cli.token = Some(tok.access_token);
    let me: MeResponse = cli.get("/me").await;
    assert_eq!(me.user.id, alice.id);
    assert_eq!(me.session.kind, "cli");
    // Device codes are single use.
    assert_eq!(
        poll().await.json::<OAuthError>().await.unwrap().error,
        "invalid_grant"
    );
}

#[tokio::test]
async fn agents_are_scoped_to_shared_vaults() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let shared = alice.create_vault("For the agent").await;
    let private = alice.create_vault("Diary").await;
    let note = NoteDoc::new();
    let u = note.set_text("agent may read this").unwrap();
    alice
        .push(&shared, vec![alice.encrypt_update(&shared, "n", &u)])
        .await
        .unwrap();

    let created: CreateAgentResponse = alice
        .api
        .post(
            "/agents",
            &CreateAgentRequest {
                name: "Assistant".into(),
            },
        )
        .await;
    let http = reqwest::Client::new();
    let tok = http
        .post(format!("{}/oauth/token", srv.base))
        .basic_auth(
            &created.credential.client_id,
            Some(&created.credential.client_secret),
        )
        .form(&[("grant_type", "client_credentials")])
        .send()
        .await
        .unwrap();
    assert_eq!(tok.status().as_u16(), 200);
    let tok: TokenResponse = tok.json().await.unwrap();
    let mut agent_api = Api::new(&srv.base);
    agent_api.token = Some(tok.access_token);

    // The agent generates its own key pair; no device or recovery needed.
    let agent_secret = notekpr_core::keys::AccountSecret::generate();
    let aid = created.agent.id.clone();
    let _: () = agent_api
        .put(
            "/me/account-key",
            &AccountSetupRequest {
                key: PublicAccountKey::new(
                    &aid,
                    1,
                    &agent_secret.public(),
                    &agent_secret.sign_account_key(&aid, 1),
                ),
                pq_keys: None,
                recovery_envelope: None,
                device: None,
            },
        )
        .await;
    // Agents cannot create vaults or manage agents.
    assert_eq!(
        agent_api.status::<()>(Method::GET, "/agents", None).await,
        403
    );

    alice.share(&shared, &aid, Role::Viewer).await.unwrap();
    let vaults: Vec<VaultInfo> = agent_api.get("/vaults").await;
    assert_eq!(
        vaults.iter().map(|v| v.id.clone()).collect::<Vec<_>>(),
        vec![shared.clone()]
    );
    assert_eq!(
        agent_api
            .status::<()>(
                Method::GET,
                &format!("/vaults/{private}/changes?since=0"),
                None
            )
            .await,
        404
    );

    let mut agent = User {
        api: agent_api.clone(),
        id: aid.clone(),
        name: "agent".into(),
        account: agent_secret,
        device: DeviceKey::generate(),
        device_id: String::new(),
        recovery: notekpr_core::keys::RecoveryKey::generate(),
        keyrings: Default::default(),
    };
    agent.load_keys(&shared).await.unwrap();
    let (_, n) = agent.read_vault(&shared).await;
    assert_eq!(n["n"].text(), "agent may read this");
    let w = agent.encrypt_update(&shared, "n", &note.set_text("agent edit").unwrap());
    assert_eq!(
        agent.push(&shared, vec![w.clone()]).await.unwrap_err().0,
        403
    );

    // Promote to editor: writes are attributed to the agent.
    let _: () = alice
        .api
        .call(
            Method::PATCH,
            &format!("/vaults/{shared}/members/{aid}"),
            Some(&UpdateMemberRequest {
                role: Role::Editor,
                log_entry: None,
            }),
        )
        .await
        .unwrap();
    agent.push(&shared, vec![w]).await.unwrap();
    let ch: ChangesResponse = alice
        .api
        .get(&format!("/vaults/{shared}/changes?since=1"))
        .await;
    assert_eq!(ch.updates[0].author_id, aid);

    // Revoking the credential ends the agent's sessions; other users can't see the agent.
    let bob = new_user(&srv.base, "bob").await;
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/users/{aid}"), None)
            .await,
        404
    );
    let st = alice
        .api
        .status::<()>(
            Method::DELETE,
            &format!("/agents/{aid}/credentials/{}", created.credential.client_id),
            None,
        )
        .await;
    assert_eq!(st, 204);
    assert_eq!(
        agent_api.status::<()>(Method::GET, "/vaults", None).await,
        401
    );

    // Deleting it: the owner's apps rotate the vault key it held.
    assert!(!vault_info(&alice, &shared).await.rotation_pending);
    assert_eq!(
        alice
            .api
            .status::<()>(Method::DELETE, &format!("/agents/{aid}"), None)
            .await,
        204
    );
    assert!(vault_info(&alice, &shared).await.rotation_pending);
    assert!(!vault_info(&alice, &private).await.rotation_pending);
}

#[tokio::test]
async fn attachments_prefs_admin_and_limits() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Files").await;
    let blob = alice
        .ring(&v)
        .encrypt(Purpose::Attachment, "att1", b"PNG bytes")
        .unwrap();
    let url = format!("{}/vaults/{v}/attachments/att1", srv.base);
    let st = alice
        .api
        .raw()
        .put(&url)
        .bearer_auth(alice.api.token.clone().unwrap())
        .body(blob.clone())
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(st.as_u16(), 201);
    let got = alice
        .api
        .raw()
        .get(&url)
        .bearer_auth(alice.api.token.clone().unwrap())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        alice
            .ring(&v)
            .decrypt(Purpose::Attachment, "att1", &got)
            .unwrap(),
        b"PNG bytes"
    );
    let st = bob
        .api
        .raw()
        .get(&url)
        .bearer_auth(bob.api.token.clone().unwrap())
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(st.as_u16(), 404);

    // Encrypted prefs with optimistic concurrency.
    let p: PrefsBlob = alice.api.get("/me/prefs").await;
    assert_eq!(p.version, 0);
    let ct = alice
        .account
        .seal_private(&alice.id, br#"{"favorites":[]}"#);
    let p: PrefsBlob = alice
        .api
        .put(
            "/me/prefs",
            &PutPrefsRequest {
                ciphertext: ct.clone(),
                expected_version: 0,
            },
        )
        .await;
    assert_eq!(p.version, 1);
    assert_eq!(
        alice
            .api
            .status(
                Method::PUT,
                "/me/prefs",
                Some(&PutPrefsRequest {
                    ciphertext: ct,
                    expected_version: 0
                })
            )
            .await,
        409
    );

    // First user is admin; admins see accounts, not content.
    let users: Vec<AdminUser> = alice.api.get("/admin/users").await;
    assert_eq!(users.len(), 2);
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, "/admin/users", None)
            .await,
        403
    );
    let stats: AdminStats = alice.api.get("/admin/stats").await;
    assert_eq!(stats.vaults, 1);
    assert_eq!(
        alice
            .api
            .status::<()>(Method::GET, &format!("/vaults/{v}/audit"), None)
            .await,
        200
    );

    // Oversized updates are rejected.
    let big = PushRequest {
        updates: vec![PushUpdate {
            object_id: "n".into(),
            client_update_id: random_id(),
            payload: vec![0; 3 * 1024 * 1024],
            signature: None,
            kind: Default::default(),
        }],
    };
    let resp = alice.push(&v, big.updates).await.unwrap();
    assert!(resp.results.is_empty());
    assert_eq!(resp.rejected[0].code, REJECT_TOO_LARGE);
    // Unknown API routes are JSON 404s; unauthenticated calls are 401.
    assert_eq!(
        alice.api.status::<()>(Method::GET, "/nope", None).await,
        404
    );
    assert_eq!(
        Api::new(&srv.base)
            .status::<()>(Method::GET, "/vaults", None)
            .await,
        401
    );
}

#[tokio::test]
async fn dev_login_is_disabled_outside_dev_mode() {
    let srv = start_with(|c| c.dev_mode = false).await;
    let st = Api::new(&srv.base)
        .status(
            Method::POST,
            "/auth/dev-login",
            Some(&DevLoginRequest {
                username: "x".into(),
                display_name: None,
            }),
        )
        .await;
    assert_eq!(st, 404);
    let info: ServerInfo = Api::new(&srv.base).get("/info").await;
    assert!(!info.dev_mode);
}

#[tokio::test]
async fn a_demo_says_when_it_resets() {
    let at = 1_900_000_000;
    let srv = start_with(|c| c.demo_resets_at = Some(at)).await;
    let info: ServerInfo = Api::new(&srv.base).get("/info").await;
    assert_eq!(info.demo_resets_at, Some(at * 1000));
    // Only demos (development mode) reset.
    let srv = start_with(|c| {
        c.dev_mode = false;
        c.demo_resets_at = Some(at);
    })
    .await;
    let info: ServerInfo = Api::new(&srv.base).get("/info").await;
    assert_eq!(info.demo_resets_at, None);
}

#[tokio::test]
async fn the_feedback_link_is_the_operators_to_change_or_turn_off() {
    let srv = start().await;
    let info: ServerInfo = Api::new(&srv.base).get("/info").await;
    assert_eq!(
        info.feedback_url.as_deref(),
        Some(notekpr_server::config::FEEDBACK_URL)
    );
    let srv = start_with(|c| c.feedback_url = " https://feedback.example.org/ ".into()).await;
    let info: ServerInfo = Api::new(&srv.base).get("/info").await;
    assert_eq!(
        info.feedback_url.as_deref(),
        Some("https://feedback.example.org/")
    );
    // Empty: no link; and nothing but a plain web address becomes one.
    for off in [
        "",
        "javascript:alert(1)",
        "https://us@feedback.example.org/",
    ] {
        let srv = start_with(|c| c.feedback_url = off.into()).await;
        let info: ServerInfo = Api::new(&srv.base).get("/info").await;
        assert_eq!(info.feedback_url, None, "{off:?}");
    }
}

#[tokio::test]
async fn backup_and_restore_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("live");
    let mut cfg = notekpr_server::config::Config::for_tests(data.clone());
    cfg.dev_mode = true;
    let (app, state) = notekpr_server::build_for_tests(cfg).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base = format!("http://{addr}/api/v1");
    let mut alice = new_user(&base, "alice").await;
    let v = alice.create_vault("Backed up").await;
    let note = NoteDoc::new();
    let u = note.set_text("survives a restore").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
        .await
        .unwrap();
    let blob = alice
        .ring(&v)
        .encrypt(Purpose::Attachment, "a1", b"file bytes")
        .unwrap();
    let st = alice
        .api
        .raw()
        .put(format!("{base}/vaults/{v}/attachments/a1"))
        .bearer_auth(alice.api.token.clone().unwrap())
        .body(blob)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(st.as_u16(), 201);

    // Online backup while the server is running.
    let backup = dir.path().join("backup.db");
    notekpr_server::db::backup_to(&state.db, &backup)
        .await
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&std::fs::read(&backup).unwrap()).contains("survives a restore")
    );

    // Restore into a fresh data directory and run a new server on it.
    let restored = dir.path().join("restored");
    let target = restored.join("notekpr.db");
    assert!(
        notekpr_server::db::restore_from(&target, &backup)
            .await
            .unwrap()
            .is_none()
    );
    // The backup is the database; its files are in the store, which the
    // restored server must use: one without them is refused.
    let cfg2 = notekpr_server::config::Config::for_tests(restored.clone());
    let refused = notekpr_server::build(cfg2.clone(), None)
        .await
        .err()
        .unwrap();
    assert!(
        refused
            .to_string()
            .contains("holds none of this server's newest attachments")
    );
    let mut cfg2 = cfg2;
    cfg2.file_store = Some(data.join("files").display().to_string());
    let (app2, _s2) = notekpr_server::build_for_tests(cfg2).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app2.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    // The old session token and keys keep working against the restored server.
    alice.api.base = format!("http://{addr2}/api/v1");
    alice.load_keys(&v).await.unwrap();
    let (_, notes) = alice.read_vault(&v).await;
    assert_eq!(notes["n"].text(), "survives a restore");
    let got = alice
        .api
        .raw()
        .get(format!("{}/vaults/{v}/attachments/a1", alice.api.base))
        .bearer_auth(alice.api.token.clone().unwrap())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(
        alice
            .ring(&v)
            .decrypt(Purpose::Attachment, "a1", &got)
            .unwrap(),
        b"file bytes"
    );
    // Restoring over an existing database keeps the previous copy aside.
    let aside = notekpr_server::db::restore_from(&dir.path().join("restored2/notekpr.db"), &backup)
        .await
        .unwrap();
    assert!(aside.is_none());
    let aside = notekpr_server::db::restore_from(&dir.path().join("restored2/notekpr.db"), &backup)
        .await
        .unwrap();
    assert!(aside.is_some_and(|p| p.exists()));
}

#[tokio::test]
async fn writes_with_a_replaced_vault_key_are_refused() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();
    let note = NoteDoc::new();
    let u = note.set_text("before").unwrap();
    bob.push(&v, vec![bob.encrypt_update(&v, "n1", &u)])
        .await
        .unwrap();

    // The owner rotates the key (e.g. after removing someone); Bob's client
    // hasn't noticed yet and still encrypts with the old key.
    alice.rotate(&v).await;
    let u = note.set_text("after").unwrap();
    let stale = bob.encrypt_update(&v, "n1", &u);
    let resp = bob.push(&v, vec![stale]).await.unwrap();
    assert_eq!(resp.rejected[0].code, REJECT_STALE_KEY);
    // Snapshots too.
    let snap = CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq: 1,
        payload: bob
            .ring(&v)
            .encrypt(Purpose::Snapshot, "n1", &note.encode_state())
            .unwrap(),
        signature: None,
        carries: false,
    };
    assert_eq!(
        bob.api
            .status(
                Method::POST,
                &format!("/vaults/{v}/objects/n1/snapshots"),
                Some(&snap)
            )
            .await,
        412
    );
    // After reloading keys the same change goes through.
    bob.load_keys(&v).await.unwrap();
    bob.push(&v, vec![bob.encrypt_update(&v, "n1", &u)])
        .await
        .unwrap();
}

#[tokio::test]
async fn agents_stop_when_their_owner_is_disabled() {
    let srv = start().await;
    let admin = new_user(&srv.base, "admin").await; // first user: administrator
    let bob = new_user(&srv.base, "bob").await;
    let created: CreateAgentResponse = bob
        .api
        .post(
            "/agents",
            &CreateAgentRequest {
                name: "Helper".into(),
            },
        )
        .await;
    let tok: TokenResponse = reqwest::Client::new()
        .post(format!("{}/oauth/token", srv.base))
        .basic_auth(
            &created.credential.client_id,
            Some(&created.credential.client_secret),
        )
        .form(&[("grant_type", "client_credentials")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut agent_api = Api::new(&srv.base);
    agent_api.token = Some(tok.access_token);
    assert_eq!(
        agent_api.status::<()>(Method::GET, "/vaults", None).await,
        200
    );

    let st = admin
        .api
        .status(
            Method::PATCH,
            &format!("/admin/users/{}", bob.id),
            Some(&AdminUpdateUser {
                disabled: Some(true),
                ..Default::default()
            }),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(
        agent_api.status::<()>(Method::GET, "/vaults", None).await,
        401
    );
}

#[tokio::test]
async fn large_catch_ups_are_split_into_pages() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Big").await;
    // Nine updates of ~1.9 MB: more than one 16 MiB page.
    for i in 0..9 {
        let payload = vec![b'x'; 1_900_000];
        let p = alice.encrypt_update(&v, &format!("n{i}"), &payload);
        alice.push(&v, vec![p]).await.unwrap();
    }
    let mut since = 0;
    let mut pages = 0;
    let mut seen = 0;
    loop {
        let ch: ChangesResponse = alice
            .api
            .get(&format!(
                "/vaults/{v}/changes?since={since}&snapshots={}",
                pages == 0
            ))
            .await;
        let bytes: usize = ch.updates.iter().map(|u| u.payload.len()).sum();
        assert!(bytes <= 16 << 20 || ch.updates.len() == 1);
        seen += ch.updates.len();
        pages += 1;
        since = ch.next_since;
        if !ch.has_more {
            break;
        }
    }
    assert_eq!(seen, 9);
    assert!(pages >= 2);
}

#[tokio::test]
async fn snapshots_of_one_note_by_one_person_have_a_cooldown() {
    let srv = start().await;
    srv.set(InstanceSettingsUpdate {
        snapshot_cooldown_secs: Some(30),
        ..Default::default()
    })
    .await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("V").await;
    let note = NoteDoc::new();
    let u = note.set_text("hello").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n1", &u)])
        .await
        .unwrap();
    let snap = || CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq: 1,
        payload: alice
            .ring(&v)
            .encrypt(Purpose::Snapshot, "n1", &note.encode_state())
            .unwrap(),
        signature: None,
        carries: false,
    };
    let path = format!("/vaults/{v}/objects/n1/snapshots");
    assert_eq!(
        alice.api.status(Method::POST, &path, Some(&snap())).await,
        201
    );
    assert_eq!(
        alice.api.status(Method::POST, &path, Some(&snap())).await,
        429
    );
}

#[tokio::test]
async fn one_bad_update_does_not_block_its_batch() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Home").await;
    let note = NoteDoc::new();
    let good1 = alice.encrypt_update(&v, "n", &note.set_text("one").unwrap());
    let good2 = alice.encrypt_update(&v, "n", &note.set_text("one two").unwrap());
    let big = PushUpdate {
        object_id: "m".into(),
        client_update_id: random_id(),
        payload: vec![1; 3 * 1024 * 1024],
        signature: None,
        kind: Default::default(),
    };
    let big_id = big.client_update_id.clone();
    let resp = alice
        .push(&v, vec![good1.clone(), big, good2.clone()])
        .await
        .unwrap();
    let stored: Vec<&str> = resp
        .results
        .iter()
        .map(|r| r.client_update_id.as_str())
        .collect();
    assert_eq!(
        stored,
        vec![
            good1.client_update_id.as_str(),
            good2.client_update_id.as_str()
        ]
    );
    assert_eq!(resp.rejected.len(), 1);
    assert_eq!(resp.rejected[0].client_update_id, big_id);
    assert_eq!(resp.rejected[0].object_id, "m");
    assert_eq!(resp.rejected[0].code, REJECT_TOO_LARGE);

    // Over the WebSocket the refusal comes in an acknowledgement.
    let mut ws = Ws::connect(&srv.ws, alice.api.token.as_ref().unwrap()).await;
    ws.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: Some(resp.head_seq),
        object_id: None,
    })
    .await;
    ws.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;
    let good3 = alice.encrypt_update(&v, "n", &note.set_text("one two three").unwrap());
    let big = PushUpdate {
        object_id: "m".into(),
        client_update_id: random_id(),
        payload: vec![1; 3 * 1024 * 1024],
        signature: None,
        kind: Default::default(),
    };
    ws.send(&ClientMessage::Push {
        vault_id: v.clone(),
        updates: vec![big, good3.clone()],
    })
    .await;
    let mut acked = Vec::new();
    let mut refused = Vec::new();
    while acked.is_empty() || refused.is_empty() {
        let (a, r) = ws
            .until(|m| match m {
                ServerMessage::Ack {
                    results, rejected, ..
                } => Some((results.clone(), rejected.clone())),
                _ => None,
            })
            .await;
        acked.extend(a);
        refused.extend(r);
    }
    assert_eq!(acked[0].client_update_id, good3.client_update_id);
    assert_eq!(refused[0].code, REJECT_TOO_LARGE);
}

/// Every write that depends on a role follows role changes and removals.
/// These handlers repeat their checks inside the write transaction (S-L1);
/// the race that closes can't be provoked from here, but this covers the
/// handlers themselves.
#[tokio::test]
async fn role_dependent_writes_follow_role_changes() {
    use notekpr_core::engine;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Team").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();

    // A note shared with carol, so bob can retitle it as an editor.
    let n1 = NoteDoc::new();
    let u1 = n1.set_text("plans").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n1", &u1)])
        .await
        .unwrap();
    let (doc_ring, req) = engine::start_sharing(
        alice.ring(&v),
        "n1",
        &engine::ObjectMeta::titled("Plans"),
        &n1.encode_state(),
        1,
    )
    .unwrap();
    let _: () = alice
        .api
        .put(&format!("/vaults/{v}/objects/n1/key"), &req)
        .await;
    let carol_pub: PublicUser = carol.public();
    let _: ObjectShareInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n1/shares"),
            &AddObjectShareRequest {
                user_id: carol.id.clone(),
                role: Role::Viewer,
                envelope: engine::object_share_envelope(
                    &doc_ring,
                    "n1",
                    &carol_pub,
                    &notekpr_core::engine::KemKeys::none(),
                )
                .unwrap(),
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
    let title = |t: &str| ObjectMetaUpdate {
        encrypted_meta: engine::ObjectMeta::titled(t)
            .encrypt(&doc_ring, "n1")
            .unwrap(),
    };
    let meta_path = format!("/vaults/{v}/objects/n1/meta");
    let share_path = format!("/vaults/{v}/objects/n1/shares/{}", carol.id);
    let to_editor = UpdateMemberRequest {
        role: Role::Editor,
        log_entry: None,
    };

    // As an editor, bob writes; only the owner manages shares and the vault,
    // and deletes for good.
    assert_eq!(put_attachment(&bob, &v, "a1").await, 201);
    assert_eq!(put_attachment(&bob, &v, "a2").await, 201);
    let a1 = format!("/vaults/{v}/attachments/a1");
    let a2 = format!("/vaults/{v}/attachments/a2");
    assert_eq!(bob.api.status::<()>(Method::DELETE, &a1, None).await, 403);
    assert_eq!(
        bob.api
            .status(Method::PUT, &meta_path, Some(&title("Plan B")))
            .await,
        204
    );
    assert_eq!(
        bob.api
            .status(Method::PATCH, &share_path, Some(&to_editor))
            .await,
        403
    );
    assert_eq!(
        carol
            .api
            .status(Method::PATCH, &share_path, Some(&to_editor))
            .await,
        404
    );
    assert_eq!(
        alice
            .api
            .status(Method::PATCH, &share_path, Some(&to_editor))
            .await,
        204
    );
    let archive = UpdateVaultRequest {
        encrypted_meta: None,
        archived: Some(true),
        ..Default::default()
    };
    assert_eq!(
        bob.api
            .status(Method::PATCH, &format!("/vaults/{v}"), Some(&archive))
            .await,
        403
    );
    let info: VaultInfo = alice
        .api
        .call(Method::PATCH, &format!("/vaults/{v}"), Some(&archive))
        .await
        .unwrap();
    assert!(info.archived);

    // Demoted to viewer, bob can't change anything any more.
    let to_viewer = UpdateMemberRequest {
        role: Role::Viewer,
        log_entry: None,
    };
    assert_eq!(
        alice
            .api
            .status(
                Method::PATCH,
                &format!("/vaults/{v}/members/{}", bob.id),
                Some(&to_viewer)
            )
            .await,
        204
    );
    assert_eq!(put_attachment(&bob, &v, "a3").await, 403);
    assert_eq!(bob.api.status::<()>(Method::DELETE, &a2, None).await, 403);
    assert_eq!(
        bob.api
            .status(Method::PUT, &meta_path, Some(&title("Plan C")))
            .await,
        403
    );
    assert_eq!(
        bob.api
            .status::<()>(Method::DELETE, &format!("/vaults/{v}/objects/n1"), None)
            .await,
        403
    );
    let w = bob.encrypt_update(&v, "n2", &NoteDoc::new().set_text("x").unwrap());
    assert_eq!(bob.push(&v, vec![w]).await.unwrap_err().0, 403);

    // Once removed, bob gets no envelope back, and everything is 404 to him.
    assert_eq!(alice.remove(&v, &bob.id).await, 204);
    let bob_pub: PublicUser = bob.public();
    let (epoch, key) = alice.ring(&v).current().unwrap();
    let grant = GrantKeysRequest {
        envelopes: vec![KeyEnvelope {
            user_id: bob.id.clone(),
            epoch,
            envelope: keys::wrap_vault_key(
                key,
                &v,
                epoch,
                &bob.id,
                notekpr_core::keys::Recipient::X25519(
                    &bob_pub.account_key.unwrap().verify().unwrap().enc_public,
                ),
            )
            .unwrap(),
            signature: None,
            signed_by: None,
            pq_signature: None,
        }],
    };
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &format!("/vaults/{v}/keys/grant"),
                Some(&grant)
            )
            .await,
        400
    );
    assert_eq!(bob.load_keys(&v).await, Err(404));
    assert_eq!(bob.api.status::<()>(Method::DELETE, &a2, None).await, 404);
    assert_eq!(
        bob.api
            .status(Method::PUT, &meta_path, Some(&title("Plan D")))
            .await,
        404
    );
    // The owner still can.
    assert_eq!(alice.api.status::<()>(Method::DELETE, &a2, None).await, 204);
}

#[tokio::test]
async fn a_snapshot_carrying_changes_the_log_lacks_reaches_everyone() {
    let srv = start().await;
    srv.set(InstanceSettingsUpdate {
        snapshot_retention: Some(2),
        ..Default::default()
    })
    .await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Plans").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();
    let note = NoteDoc::new();
    let u = note.set_text("short").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u)])
        .await
        .unwrap();
    let ch: ChangesResponse = bob.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let head = ch.head_seq;
    let mut wb = Ws::connect(&srv.ws, bob.api.token.as_ref().unwrap()).await;
    wb.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: Some(head),
        object_id: None,
    })
    .await;
    wb.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;

    // Alice's change too large for one update goes out in a snapshot of
    // the whole note, marked as carrying it.
    note.set_text(&"a long line ".repeat(500)).unwrap();
    let snapshot = |carries: bool, covers_seq: i64| CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq,
        payload: alice
            .ring(&v)
            .encrypt(Purpose::Snapshot, "n", &note.encode_state())
            .unwrap(),
        signature: None,
        carries,
    };
    let carrier = snapshot(true, head);
    let _: SnapshotInfo = alice
        .api
        .post(&format!("/vaults/{v}/objects/n/snapshots"), &carrier)
        .await;
    // Live, to everyone subscribed...
    let live = wb
        .until(|m| match m {
            ServerMessage::Snapshot { snapshot, .. } => Some(snapshot.clone()),
            _ => None,
        })
        .await;
    assert_eq!(live.id, carrier.snapshot_id);
    let got = NoteDoc::new();
    let plain = bob
        .ring(&v)
        .decrypt(Purpose::Snapshot, "n", &live.payload)
        .unwrap();
    got.apply_update(&plain).unwrap();
    assert_eq!(got.text(), note.text());
    // ...and with every catch-up from before it, also on later pages (which
    // carry no snapshots otherwise).
    let carried_in =
        |ch: &ChangesResponse| ch.snapshots.iter().any(|s| s.id == carrier.snapshot_id);
    let ch: ChangesResponse = bob
        .api
        .get(&format!("/vaults/{v}/changes?since={head}&snapshots=false"))
        .await;
    assert!(carried_in(&ch));
    // Ordinary snapshots never come with a catch-up; nor does it after it.
    let u2 = note.set_text("short again").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &u2)])
        .await
        .unwrap();
    let ordinary = snapshot(false, head + 1);
    let _: SnapshotInfo = alice
        .api
        .post(&format!("/vaults/{v}/objects/n/snapshots"), &ordinary)
        .await;
    let ch: ChangesResponse = bob
        .api
        .get(&format!("/vaults/{v}/changes?since={head}&snapshots=false"))
        .await;
    assert!(!ch.snapshots.iter().any(|s| s.id == ordinary.snapshot_id));
    let later: ChangesResponse = bob
        .api
        .get(&format!(
            "/vaults/{v}/changes?since={}&snapshots=false",
            head + 1
        ))
        .await;
    assert!(!carried_in(&later));
    // Revision retention keeps the newest one carrying changes.
    for _ in 0..3 {
        let _: SnapshotInfo = alice
            .api
            .post(
                &format!("/vaults/{v}/objects/n/snapshots"),
                &snapshot(false, head + 1),
            )
            .await;
    }
    let ch: ChangesResponse = bob
        .api
        .get(&format!("/vaults/{v}/changes?since={head}&snapshots=false"))
        .await;
    assert!(carried_in(&ch));
}

/// Deleting one's own account: the vaults one owns go for everyone; one
/// leaves the others (their owners' apps renew the keys one held, also of
/// notes shared with one); one's agents and sessions end. Signing in again
/// makes a new account.
#[tokio::test]
async fn deleting_ones_account_takes_what_one_has_and_leaves_the_rest() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let mut carol = new_user(&srv.base, "carol").await;
    let team = alice.create_signed_vault("Team").await;
    assert_eq!(add_signed(&alice, &team, &bob, Role::Editor).await, 201);
    let own = alice.create_vault("Own").await;
    let club = carol.create_vault("Club").await;
    carol.share(&club, &alice.id, Role::Editor).await.unwrap();
    let diary = carol.create_vault("Diary").await;
    share_note(&carol, &diary, "n1", &alice).await;
    let agent: CreateAgentResponse = alice
        .api
        .post(
            "/agents",
            &CreateAgentRequest {
                name: "Helper".into(),
            },
        )
        .await;
    let agent_token = srv_token(&srv, &agent).await;
    bob.load_keys(&team).await.unwrap();
    let mut ws = Ws::connect(&srv.ws, bob.api.token.as_ref().unwrap()).await;
    ws.send(&ClientMessage::Subscribe {
        vault_id: team.clone(),
        since: Some(0),
        object_id: None,
    })
    .await;
    ws.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;

    // Agents can't; people can, but not as the last owner of a vault
    // others are in: someone else is made an owner of it first.
    let mut agent_api = Api::new(&srv.base);
    agent_api.token = Some(agent_token);
    assert_eq!(
        agent_api.status::<()>(Method::DELETE, "/me", None).await,
        403
    );
    let (st, msg) = alice
        .api
        .call::<(), serde_json::Value>(Method::DELETE, "/me", None)
        .await
        .unwrap_err();
    assert_eq!(
        (st, msg.contains("last owner of 1 vault")),
        (409, true),
        "{msg}"
    );
    assert_eq!(set_role(&alice, &team, &bob, Role::Owner).await, 204);
    assert_eq!(
        alice.api.status::<()>(Method::DELETE, "/me", None).await,
        204
    );

    // The vault they shared stays, the other owner's, and they are gone from
    // it at once; the one only they had goes.
    ws.until(|m| match m {
        ServerMessage::VaultEvent {
            event: VaultEventKind::MembersChanged,
            ..
        } => Some(()),
        _ => None,
    })
    .await;
    let info = vault_info(&bob, &team).await;
    assert_eq!((info.owner_id, info.role), (bob.id.clone(), Role::Owner));
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vaults WHERE id = ?")
        .bind(&own)
        .fetch_one(&srv.state.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
    // The vault and the note they were in renew their keys.
    let club_info = vault_info(&carol, &club).await;
    assert!(club_info.rotation_pending);
    let members: Vec<MemberInfo> = carol.api.get(&format!("/vaults/{club}/members")).await;
    assert!(members.iter().all(|m| m.user.id != alice.id));
    assert_eq!(
        vault_info(&carol, &diary).await.notes_rotation_pending,
        ["n1"]
    );
    // Their sessions and agents end.
    assert_eq!(alice.api.status::<()>(Method::GET, "/me", None).await, 401);
    assert_eq!(agent_api.status::<()>(Method::GET, "/me", None).await, 401);
    // Signing in again is a new account.
    let (_, again) = dev_login(&srv.base, "alice").await;
    assert_ne!(again.user.id, alice.id);
}

/// An agent's token from its client credentials.
async fn srv_token(srv: &TestServer, agent: &CreateAgentResponse) -> String {
    let tok: TokenResponse = reqwest::Client::new()
        .post(format!("{}/oauth/token", srv.base))
        .basic_auth(
            &agent.credential.client_id,
            Some(&agent.credential.client_secret),
        )
        .form(&[("grant_type", "client_credentials")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    tok.access_token
}
