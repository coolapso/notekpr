//! Public links (docs/protocol.md §5.7): owners make and end them, only the
//! owner who made one puts up its copies, anyone reads them without an
//! account, and they end with their note, their vault or their maker's
//! ownership.

use std::collections::BTreeMap;

use crate::common::*;
use notekpr_core::doc::NoteDoc;
use notekpr_core::protocol::*;
use notekpr_core::public::{LinkKeys, PublicNote, Reader, file_id};
use reqwest::Method;

/// A note with some text: its id.
async fn note(u: &User, v: &str) -> String {
    let o = notekpr_core::random_id();
    let update = NoteDoc::new().set_text("hello").unwrap();
    u.push(v, vec![u.encrypt_update(v, &o, &update)])
        .await
        .unwrap();
    o
}

/// A new link's keys and the request making it.
fn link(u: &User, v: &str, o: &str) -> (LinkKeys, CreatePublicLink) {
    let keys = LinkKeys::generate();
    let req = CreatePublicLink {
        id: keys.id(),
        verify_key: keys.verify_key().to_vec(),
        key_envelope: keys.seal(&u.account, &u.id, v, o),
    };
    (keys, req)
}

async fn make(
    u: &User,
    v: &str,
    o: &str,
    req: &CreatePublicLink,
) -> Result<PublicLinkInfo, (u16, String)> {
    u.api
        .call(
            Method::POST,
            &format!("/vaults/{v}/objects/{o}/public"),
            Some(req),
        )
        .await
}

fn copy_of(text: &str, files: BTreeMap<String, notekpr_core::public::PublicFile>) -> PublicNote {
    PublicNote {
        v: 1,
        title: "Plans".into(),
        icon: None,
        picture: None,
        text: text.into(),
        files,
        gone: false,
        published_at: 1,
    }
}

async fn put_copy(
    u: &User,
    keys: &LinkKeys,
    note: &PublicNote,
    files: Vec<String>,
    covers_seq: i64,
) -> Result<(), (u16, String)> {
    let sealed = keys.seal_copy(note);
    u.api
        .call(
            Method::PUT,
            &format!("/public/{}/copy", keys.id()),
            Some(&PublicCopyUpdate {
                copy: sealed.copy,
                signature: sealed.signature,
                files,
                covers_seq,
            }),
        )
        .await
}

async fn put_file(api: &Api, link: &str, id: &str, bytes: Vec<u8>) -> u16 {
    let mut r = api
        .raw()
        .put(format!("{}/public/{link}/files/{id}", api.base));
    if let Some(t) = &api.token {
        r = r.bearer_auth(t);
    }
    r.body(bytes).send().await.unwrap().status().as_u16()
}

/// What someone with the link and no account gets.
async fn read(base: &str, id: &str) -> Result<PublicCopyResponse, u16> {
    let resp = reqwest::get(format!("{base}/public/{id}")).await.unwrap();
    match resp.status().as_u16() {
        200 => Ok(resp.json().await.unwrap()),
        st => Err(st),
    }
}

async fn storage(u: &User, v: &str) -> u64 {
    let info: VaultInfo = u.api.get(&format!("/vaults/{v}")).await;
    info.storage_bytes
}

#[tokio::test]
async fn a_public_note_is_read_without_an_account() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let o = note(&alice, &v).await;
    let (keys, req) = link(&alice, &v, &o);
    let made = make(&alice, &v, &o, &req).await.unwrap();
    assert_eq!(made.id, keys.id());
    assert_eq!(
        made.key_envelope.as_deref(),
        Some(req.key_envelope.as_slice())
    );
    // Nothing to read before a first copy.
    assert_eq!(read(&srv.base, &keys.id()).await.unwrap_err(), 404);

    // A file, named by its hash.
    let (fid, fct) = keys.seal_file(b"a picture");
    assert_eq!(
        put_file(&alice.api, &keys.id(), &fid, fct.clone()).await,
        201
    );
    assert_eq!(
        put_file(&alice.api, &keys.id(), &fid, fct.clone()).await,
        200
    );
    let wrong = file_id(b"something else");
    assert_eq!(
        put_file(&alice.api, &keys.id(), &wrong, fct.clone()).await,
        400
    );

    let before = storage(&alice, &v).await;
    let mut files = BTreeMap::new();
    files.insert(
        fid.clone(),
        notekpr_core::public::PublicFile {
            name: "pic.png".into(),
            mime: "image/png".into(),
            size: 9,
            of: "att".into(),
        },
    );
    let copy = copy_of(&format!("![[{fid}.png]]"), files);
    let head: VaultInfo = alice.api.get(&format!("/vaults/{v}")).await;
    put_copy(&alice, &keys, &copy, vec![fid.clone()], head.head_seq)
        .await
        .unwrap();
    assert!(storage(&alice, &v).await > before, "the copy counts");

    // Anyone, with the link: no account, no token.
    let got = read(&srv.base, &keys.id()).await.unwrap();
    let address = keys.address("https://notes.example");
    let (id, fragment) = notekpr_core::public::parse_address(&address).unwrap();
    let reader = Reader::new(&id, &fragment.unwrap()).unwrap();
    let opened = reader
        .open_copy(&got.verify_key, &got.copy, &got.signature)
        .unwrap();
    assert_eq!(opened, copy);
    let resp = reqwest::get(format!("{}/public/{}/files/{fid}", srv.base, keys.id()))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.headers()["content-type"], "application/octet-stream");
    let bytes = resp.bytes().await.unwrap();
    assert_eq!(reader.open_file(&fid, &bytes).unwrap(), b"a picture");

    // Members see it; only its maker gets its keys.
    let list: PublicLinksResponse = alice.api.get(&format!("/vaults/{v}/public")).await;
    assert_eq!(list.links.len(), 1);
    assert_eq!(list.links[0].files.as_deref(), Some(&[fid.clone()][..]));
    let bob = new_user(&srv.base, "bob").await;
    alice.share(&v, &bob.id, Role::Viewer).await.unwrap();
    let theirs: PublicLinksResponse = bob.api.get(&format!("/vaults/{v}/public")).await;
    assert_eq!(theirs.links[0].id, keys.id());
    assert!(theirs.links[0].key_envelope.is_none() && theirs.links[0].verify_key.is_none());
    let carol = new_user(&srv.base, "carol").await;
    assert_eq!(
        carol
            .api
            .status::<()>(Method::GET, &format!("/vaults/{v}/public"), None)
            .await,
        404
    );

    // A later copy drops files it no longer names.
    put_copy(
        &alice,
        &keys,
        &copy_of("text only", BTreeMap::new()),
        vec![],
        head.head_seq,
    )
    .await
    .unwrap();
    let gone = reqwest::get(format!("{}/public/{}/files/{fid}", srv.base, keys.id()))
        .await
        .unwrap();
    assert_eq!(gone.status().as_u16(), 404);

    // Turned off: gone for everyone, and its id is never made again.
    let off = alice
        .api
        .status::<()>(
            Method::DELETE,
            &format!("/vaults/{v}/objects/{o}/public"),
            None,
        )
        .await;
    assert_eq!(off, 204);
    assert_eq!(read(&srv.base, &keys.id()).await.unwrap_err(), 404);
    assert_eq!(make(&alice, &v, &o, &req).await.unwrap_err().0, 409);
    let (_, again) = link(&alice, &v, &o);
    make(&alice, &v, &o, &again).await.unwrap();
    let audit: Vec<AuditEntry> = alice.api.get(&format!("/vaults/{v}/audit")).await;
    for action in ["public_link_made", "public_link_ended"] {
        assert!(audit.iter().any(|e| e.action == action), "{action}");
    }
}

#[tokio::test]
async fn only_its_maker_puts_up_copies_and_only_signed_ones() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let o = note(&alice, &v).await;
    let (keys, req) = link(&alice, &v, &o);
    make(&alice, &v, &o, &req).await.unwrap();
    let head: VaultInfo = alice.api.get(&format!("/vaults/{v}")).await;
    let copy = copy_of("hi", BTreeMap::new());

    // An editor of the vault, and a stranger.
    let bob = new_user(&srv.base, "bob").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    let carol = new_user(&srv.base, "carol").await;
    assert_eq!(
        put_copy(&bob, &keys, &copy, vec![], 0).await.unwrap_err().0,
        403
    );
    assert_eq!(
        put_copy(&carol, &keys, &copy, vec![], 0)
            .await
            .unwrap_err()
            .0,
        404
    );
    let (fid, fct) = keys.seal_file(b"x");
    assert_eq!(put_file(&bob.api, &keys.id(), &fid, fct.clone()).await, 403);
    assert_eq!(
        put_file(&Api::new(&srv.base), &keys.id(), &fid, fct).await,
        401
    );

    // Signed with another key: refused.
    let other = LinkKeys::generate();
    let sealed = other.seal_copy(&copy);
    let st = alice
        .api
        .status(
            Method::PUT,
            &format!("/public/{}/copy", keys.id()),
            Some(&PublicCopyUpdate {
                copy: sealed.copy,
                signature: sealed.signature,
                files: vec![],
                covers_seq: 0,
            }),
        )
        .await;
    assert_eq!(st, 400);
    // Beyond the vault's log, or naming a file not stored.
    assert_eq!(
        put_copy(&alice, &keys, &copy, vec![], head.head_seq + 1)
            .await
            .unwrap_err()
            .0,
        400
    );
    let missing = file_id(b"never uploaded");
    let (st, msg) = put_copy(&alice, &keys, &copy, vec![missing.clone()], 0)
        .await
        .unwrap_err();
    assert_eq!(st, 409);
    assert!(msg.contains(&missing), "{msg}");
    // A copy covering less than the one stored is refused.
    put_copy(&alice, &keys, &copy, vec![], head.head_seq)
        .await
        .unwrap();
    assert_eq!(
        put_copy(&alice, &keys, &copy, vec![], head.head_seq - 1)
            .await
            .unwrap_err()
            .0,
        409
    );
    put_copy(&alice, &keys, &copy, vec![], head.head_seq)
        .await
        .unwrap();
}

#[tokio::test]
async fn what_cannot_be_made_public() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let o = note(&alice, &v).await;

    // Not the index, comments, a drawing, or a note the vault doesn't have.
    for bad in ["index".to_string(), format!("c_{o}")] {
        let (_, req) = link(&alice, &v, &bad);
        assert_eq!(make(&alice, &v, &bad, &req).await.unwrap_err().0, 400);
    }
    let d = notekpr_core::random_id();
    alice.make_drawing(&v, &d).await;
    let (_, req) = link(&alice, &v, &d);
    assert_eq!(make(&alice, &v, &d, &req).await.unwrap_err().0, 400);
    let nothing = notekpr_core::random_id();
    let (_, req) = link(&alice, &v, &nothing);
    assert_eq!(make(&alice, &v, &nothing, &req).await.unwrap_err().0, 404);

    // An id not derived from its key.
    let (_, mut req) = link(&alice, &v, &o);
    req.id = LinkKeys::generate().id();
    assert_eq!(make(&alice, &v, &o, &req).await.unwrap_err().0, 400);

    // Only owners make links; one per note.
    let bob = new_user(&srv.base, "bob").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    let (_, req) = link(&bob, &v, &o);
    assert_eq!(make(&bob, &v, &o, &req).await.unwrap_err().0, 403);
    let (_, req) = link(&alice, &v, &o);
    make(&alice, &v, &o, &req).await.unwrap();
    let (_, req) = link(&alice, &v, &o);
    assert_eq!(make(&alice, &v, &o, &req).await.unwrap_err().0, 409);

    // Quick notes are never shared.
    let quick = alice.create_quick_notes().await.unwrap();
    alice.load_keys(&quick.id).await.unwrap();
    let q = note(&alice, &quick.id).await;
    let (_, req) = link(&alice, &quick.id, &q);
    assert_eq!(make(&alice, &quick.id, &q, &req).await.unwrap_err().0, 400);
}

#[tokio::test]
async fn a_public_note_and_an_outside_editor_exclude_each_other() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let bob = new_user(&srv.base, "bob").await;
    // Shared on its own with an editor: can't be public.
    let shared = notekpr_core::random_id();
    share_note(&alice, &v, &shared, &bob).await;
    let (_, req) = link(&alice, &v, &shared);
    let (st, _) = make(&alice, &v, &shared, &req).await.unwrap_err();
    assert_eq!(st, 409);
    // As a viewer it can.
    let _: () = alice
        .api
        .call(
            Method::PATCH,
            &format!("/vaults/{v}/objects/{shared}/shares/{}", bob.id),
            Some(&UpdateMemberRequest {
                role: Role::Viewer,
                log_entry: None,
            }),
        )
        .await
        .unwrap();
    make(&alice, &v, &shared, &req).await.unwrap();
    // Public: nobody outside the vault gets to edit it.
    let back = alice
        .api
        .status(
            Method::PATCH,
            &format!("/vaults/{v}/objects/{shared}/shares/{}", bob.id),
            Some(&UpdateMemberRequest {
                role: Role::Editor,
                log_entry: None,
            }),
        )
        .await;
    assert_eq!(back, 409);
    let carol = new_user(&srv.base, "carol").await;
    let st = alice
        .invite(&v, Some(&shared), "carol@example.com", Role::Editor)
        .await
        .unwrap_err()
        .0;
    assert_eq!(st, 409);
    alice
        .invite(
            &v,
            Some(&shared),
            &format!("{}@x.example", carol.name),
            Role::Viewer,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn links_end_with_their_note_and_their_makers_ownership() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;

    // Deleted for good.
    let o = note(&alice, &v).await;
    let (keys, req) = link(&alice, &v, &o);
    make(&alice, &v, &o, &req).await.unwrap();
    put_copy(&alice, &keys, &copy_of("x", BTreeMap::new()), vec![], 0)
        .await
        .unwrap();
    assert!(read(&srv.base, &keys.id()).await.is_ok());
    let st = alice
        .api
        .status::<()>(Method::DELETE, &format!("/vaults/{v}/objects/{o}"), None)
        .await;
    assert!(st == 200 || st == 204, "{st}");
    assert_eq!(read(&srv.base, &keys.id()).await.unwrap_err(), 404);
    let list: PublicLinksResponse = alice.api.get(&format!("/vaults/{v}/public")).await;
    assert!(list.links.is_empty());

    // Its maker no longer an owner (as when another owner demotes them).
    let p = note(&alice, &v).await;
    let (keys, req) = link(&alice, &v, &p);
    make(&alice, &v, &p, &req).await.unwrap();
    put_copy(&alice, &keys, &copy_of("y", BTreeMap::new()), vec![], 0)
        .await
        .unwrap();
    let before = storage(&alice, &v).await;
    sqlx::query("UPDATE vault_members SET role = 'editor' WHERE vault_id = ? AND user_id = ?")
        .bind(&v)
        .bind(&alice.id)
        .execute(&srv.state.db)
        .await
        .unwrap();
    assert_eq!(read(&srv.base, &keys.id()).await.unwrap_err(), 404);
    assert!(
        storage(&alice, &v).await < before,
        "its copy no longer counts"
    );
}

const ADMIN_TOKEN: &str = "notekpr_a_moderation-token-for-the-tests-0123456789";

#[tokio::test]
async fn administrators_take_links_down_and_turn_public_notes_off() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let o = note(&alice, &v).await;
    let (keys, req) = link(&alice, &v, &o);
    make(&alice, &v, &o, &req).await.unwrap();
    put_copy(&alice, &keys, &copy_of("x", BTreeMap::new()), vec![], 0)
        .await
        .unwrap();

    // Off: nothing new, and nothing shown.
    srv.set(InstanceSettingsUpdate {
        public_notes: Some(false),
        ..Default::default()
    })
    .await;
    let info: ServerInfo = Api::new(&srv.base).get("/info").await;
    assert!(!info.public_notes);
    assert_eq!(read(&srv.base, &keys.id()).await.unwrap_err(), 404);
    assert_eq!(
        put_copy(&alice, &keys, &copy_of("x", BTreeMap::new()), vec![], 0)
            .await
            .unwrap_err()
            .0,
        403
    );
    let p = note(&alice, &v).await;
    let (_, other) = link(&alice, &v, &p);
    assert_eq!(make(&alice, &v, &p, &other).await.unwrap_err().0, 403);

    // On again, through the admin API: the copy that may have gone stale
    // meanwhile isn't shown until a new one is put up.
    notekpr_server::admin_clients::ensure(
        &srv.state.db,
        "moderation",
        &AdminScope::ALL,
        &[ADMIN_TOKEN.to_string()],
    )
    .await
    .unwrap();
    let admin = Api {
        token: Some(ADMIN_TOKEN.to_string()),
        ..Api::new(&srv.base)
    };
    let _: AdminSettings = admin
        .call(
            Method::PATCH,
            "/admin/settings",
            Some(&InstanceSettingsUpdate {
                public_notes: Some(true),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    assert_eq!(read(&srv.base, &keys.id()).await.unwrap_err(), 404);
    put_copy(&alice, &keys, &copy_of("x", BTreeMap::new()), vec![], 0)
        .await
        .unwrap();
    assert!(read(&srv.base, &keys.id()).await.is_ok());

    // Reported: looked up and taken down by its id alone.
    let found: AdminPublicLink = admin.get(&format!("/admin/public/{}", keys.id())).await;
    assert_eq!(found.vault_id, v);
    assert_eq!(found.owner_id, alice.id);
    assert!(found.size > 0);
    let stats: AdminStats = admin.get("/admin/stats").await;
    assert_eq!(stats.public_links, 1);
    let bob = new_user(&srv.base, "bob").await;
    assert_eq!(
        bob.api
            .status::<()>(
                Method::DELETE,
                &format!("/admin/public/{}", keys.id()),
                None
            )
            .await,
        403
    );
    assert_eq!(
        admin
            .status::<()>(
                Method::DELETE,
                &format!("/admin/public/{}", keys.id()),
                None
            )
            .await,
        204
    );
    assert_eq!(read(&srv.base, &keys.id()).await.unwrap_err(), 404);
    assert_eq!(make(&alice, &v, &o, &req).await.unwrap_err().0, 409);
    let audit: Vec<AuditEntry> = alice.api.get(&format!("/vaults/{v}/audit")).await;
    assert!(audit.iter().any(|e| e.action == "public_link_taken_down"));
}

#[tokio::test]
async fn a_link_is_turned_off_while_the_server_is_read_only() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let o = note(&alice, &v).await;
    let (keys, req) = link(&alice, &v, &o);
    make(&alice, &v, &o, &req).await.unwrap();
    srv.set(InstanceSettingsUpdate {
        read_only: Some(true),
        ..Default::default()
    })
    .await;
    assert_eq!(
        put_copy(&alice, &keys, &copy_of("x", BTreeMap::new()), vec![], 0)
            .await
            .unwrap_err()
            .0,
        503
    );
    assert_eq!(
        alice
            .api
            .status::<()>(
                Method::DELETE,
                &format!("/vaults/{v}/objects/{o}/public"),
                None
            )
            .await,
        204
    );
}

#[tokio::test]
async fn people_a_note_is_shared_with_never_hear_it_is_public() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let bob = new_user(&srv.base, "bob").await;
    let o = notekpr_core::random_id();
    share_note(&alice, &v, &o, &bob).await;
    let _: () = alice
        .api
        .call(
            Method::PATCH,
            &format!("/vaults/{v}/objects/{o}/shares/{}", bob.id),
            Some(&UpdateMemberRequest {
                role: Role::Viewer,
                log_entry: None,
            }),
        )
        .await
        .unwrap();
    let mut ws = Ws::connect(&srv.ws, bob.api.token.as_deref().unwrap()).await;
    ws.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: None,
        object_id: Some(o.clone()),
    })
    .await;
    ws.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;
    let (_, req) = link(&alice, &v, &o);
    make(&alice, &v, &o, &req).await.unwrap();
    ws.expect_silence(300).await;
    // Nor can they list it.
    assert_eq!(
        bob.api
            .status::<()>(Method::GET, &format!("/vaults/{v}/public"), None)
            .await,
        404
    );
}

#[tokio::test]
async fn a_public_page_is_not_for_search_engines() {
    let srv = start().await;
    let origin = srv.base.trim_end_matches("/api/v1");
    let resp = reqwest::get(format!("{origin}/p/0123456789abcdef0123456789abcdef"))
        .await
        .unwrap();
    assert_eq!(resp.headers()["x-robots-tag"], "noindex, nofollow");
    let other = reqwest::get(format!("{origin}/")).await.unwrap();
    assert!(other.headers().get("x-robots-tag").is_none());
}

#[tokio::test]
async fn public_files_count_in_the_instances_storage() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_vault("Plans").await;
    let o = note(&alice, &v).await;
    let (keys, req) = link(&alice, &v, &o);
    make(&alice, &v, &o, &req).await.unwrap();
    let stored = || notekpr_server::repo::attachments::file_bytes(&srv.state.db);
    let before = stored().await.unwrap();
    let (fid, fct) = keys.seal_file(&[7u8; 5000]);
    assert_eq!(
        put_file(&alice.api, &keys.id(), &fid, fct.clone()).await,
        201
    );
    // In the file store (the tests' default), counted like an attachment.
    assert_eq!(stored().await.unwrap(), before + fct.len() as u64);
    put_copy(
        &alice,
        &keys,
        &copy_of("no files", BTreeMap::new()),
        vec![],
        0,
    )
    .await
    .unwrap();
    assert_eq!(stored().await.unwrap(), before, "a file no copy names goes");
}
