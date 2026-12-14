//! Drawings (docs/protocol.md §5.5): objects say once whether they are
//! drawings, and a vault holds as many as the instance's limit allows.

use crate::common::*;
use notekpr_core::doc::NoteDoc;
use notekpr_core::protocol::*;
use reqwest::Method;

/// What the server keeps of an object's kind.
async fn stored_kind(srv: &TestServer, v: &str, o: &str) -> String {
    sqlx::query_scalar("SELECT kind FROM objects WHERE vault_id = ? AND id = ?")
        .bind(v)
        .bind(o)
        .fetch_one(&srv.state.db)
        .await
        .unwrap()
}

/// Drawings the server counts in a vault.
async fn drawing_count(srv: &TestServer, v: &str) -> u64 {
    notekpr_server::repo::vaults::drawing_count(&srv.state.db, v)
        .await
        .unwrap()
}

/// Set the instance's drawings limit (as `PATCH /admin/settings` does).
async fn drawings_per_vault(srv: &TestServer, limit: Limit) {
    srv.state
        .instance
        .update(
            &srv.state.db,
            &InstanceSettingsUpdate {
                drawings_per_vault: Some(limit),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

/// An object says once, when it is made, whether it is a drawing: with its
/// first key, or with the update that makes it. The server counts each
/// vault's drawings, whoever drew them; until deleted for good (in the
/// trash they still count).
#[tokio::test]
async fn objects_say_once_whether_they_are_drawings() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let home = alice.create_vault("Home").await;
    let team = alice.create_vault("Team").await;
    alice.share(&team, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&team).await.unwrap();
    // Without a limit, as self-hosters have it: unlimited, none yet.
    assert_eq!(
        vault_info(&alice, &home).await.drawing_limit,
        Limit::Unlimited
    );
    assert_eq!(drawing_count(&srv, &home).await, 0);

    // With its key, or made by a pushed update.
    alice.make_drawing(&home, "d1").await;
    let r = alice
        .push(
            &home,
            vec![content(alice.ring(&home), "d2", ObjectKind::Drawing)],
        )
        .await
        .unwrap();
    assert!(r.rejected.is_empty());
    // Notes, the index and comments say nothing, or are notes whatever
    // they say.
    let (note_ring, note_key) = alice.new_key(&home, "n", ObjectKind::Note);
    alice.put_key(&home, "n", &note_key).await.unwrap();
    let r = alice
        .push(
            &home,
            vec![
                content(&note_ring, "n", ObjectKind::Note),
                content(alice.ring(&home), INDEX_OBJECT_ID, ObjectKind::Drawing),
            ],
        )
        .await
        .unwrap();
    assert!(r.rejected.is_empty());
    for (o, kind) in [
        ("d1", "drawing"),
        ("d2", "drawing"),
        ("n", "note"),
        (INDEX_OBJECT_ID, "note"),
    ] {
        assert_eq!(stored_kind(&srv, &home, o).await, kind, "{o}");
    }
    // And never change: neither a later update nor a key says otherwise.
    let r = alice
        .push(
            &home,
            vec![
                content(&note_ring, "n", ObjectKind::Drawing),
                content(alice.ring(&home), "d2", ObjectKind::Note),
            ],
        )
        .await
        .unwrap();
    assert!(r.rejected.is_empty());
    // (d2, made under the vault key, moves to its own key as older notes do.)
    let head = vault_info(&alice, &home).await.head_seq;
    let (_, adopt) = notekpr_core::engine::adopt_document_key(
        alice.ring(&home),
        "d2",
        "Sketch",
        &NoteDoc::new().encode_state(),
        head,
    )
    .unwrap();
    assert!(adopt.kind.is_note());
    alice.put_key(&home, "d2", &adopt).await.unwrap();
    assert_eq!(stored_kind(&srv, &home, "n").await, "note");
    assert_eq!(stored_kind(&srv, &home, "d2").await, "drawing");
    assert_eq!(drawing_count(&srv, &home).await, 2);

    // Each vault counts its own, whoever draws in it.
    bob.make_drawing(&team, "d3").await;
    assert_eq!(drawing_count(&srv, &team).await, 1);
    assert_eq!(drawing_count(&srv, &home).await, 2);

    // Deleted for good it no longer counts; brought back, it does again.
    let purge = format!("/vaults/{home}/objects/d1");
    assert_eq!(
        alice.api.status::<()>(Method::DELETE, &purge, None).await,
        204
    );
    assert_eq!(drawing_count(&srv, &home).await, 1);
    assert_eq!(
        alice
            .api
            .status::<()>(Method::POST, &format!("{purge}/restore"), None)
            .await,
        204
    );
    assert_eq!(drawing_count(&srv, &home).await, 2);
}

/// With a drawings limit, a new drawing in a vault holding as many as it
/// may is refused — its key with `403 limit_reached`, a pushed update alone
/// with `drawings_full` —, whoever draws; other vaults have their own room.
/// Lowering it takes nothing away.
#[tokio::test]
async fn new_drawings_wait_for_room_in_their_vault() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let home = alice.create_vault("Home").await;
    let other = alice.create_vault("Other").await;
    alice.share(&home, &bob.id, Role::Editor).await.unwrap();
    bob.load_keys(&home).await.unwrap();
    drawings_per_vault(&srv, Limit::Max(1)).await;
    // Members learn the vault's limit.
    assert_eq!(vault_info(&bob, &home).await.drawing_limit, Limit::Max(1));
    let first = alice.make_drawing(&home, "d1").await;

    // Full: a new drawing's key is refused, and saying so.
    let (_, key) = alice.new_key(&home, "d2", ObjectKind::Drawing);
    let (status, body) = alice.put_key(&home, "d2", &key).await.unwrap_err();
    assert_eq!(status, 403);
    let err: ApiError = serde_json::from_str(&body).unwrap();
    assert_eq!(err.error, ERROR_LIMIT_REACHED);
    assert!(err.message.contains("1 drawing"), "{}", err.message);
    // A pushed one alone; the rest of the push is stored, and so are edits
    // of the one there is, and new notes.
    let r = alice
        .push(
            &home,
            vec![
                content(alice.ring(&home), "d2", ObjectKind::Drawing),
                content(&first, "d1", ObjectKind::Drawing),
                content(alice.ring(&home), "n", ObjectKind::Note),
            ],
        )
        .await
        .unwrap();
    assert_eq!(r.results.len(), 2);
    assert_eq!(r.rejected.len(), 1);
    assert_eq!(
        (
            r.rejected[0].object_id.as_str(),
            r.rejected[0].code.as_str()
        ),
        ("d2", REJECT_DRAWINGS_FULL)
    );
    // Bob is refused there too.
    let r = bob
        .push(
            &home,
            vec![content(bob.ring(&home), "d3", ObjectKind::Drawing)],
        )
        .await
        .unwrap();
    assert_eq!(r.rejected[0].code, REJECT_DRAWINGS_FULL);
    // Another vault has room of its own (a drawing moved there too).
    alice.make_drawing(&other, "d4").await;

    // Deleting one for good makes room; bringing it back needs room.
    let purge = format!("/vaults/{home}/objects/d1");
    assert_eq!(
        alice.api.status::<()>(Method::DELETE, &purge, None).await,
        204
    );
    alice.make_drawing(&home, "d2").await;
    let (status, body) = alice
        .api
        .call::<(), ()>(Method::POST, &format!("{purge}/restore"), None)
        .await
        .unwrap_err();
    assert_eq!(status, 403);
    assert!(body.contains(ERROR_LIMIT_REACHED), "{body}");

    // Lowered to none: what there is stays and is edited, no new one.
    drawings_per_vault(&srv, Limit::Max(0)).await;
    let r = alice
        .push(
            &home,
            vec![
                content(alice.ring(&home), "d5", ObjectKind::Drawing),
                content(alice.ring(&home), "n", ObjectKind::Note),
            ],
        )
        .await
        .unwrap();
    assert_eq!(r.results.len(), 1);
    assert_eq!(r.rejected[0].object_id, "d5");
    assert_eq!(drawing_count(&srv, &home).await, 1);
}
