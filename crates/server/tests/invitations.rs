//! Sharing by invitation (docs/protocol.md §5.6): vaults and single notes
//! are shared with people who accepted an invitation.

use crate::common::*;
use notekpr_core::doc::NoteDoc;
use notekpr_core::keys;
use notekpr_core::protocol::*;
use notekpr_core::random_id;
use reqwest::Method;

/// Sharing is by invitation (protocol.md §5.6): an address tells the
/// sharer nothing about whether it has an account; the person accepts or
/// declines (which the owners aren't told); only then does an owner's app
/// add them, with the invitation's id. Nobody else can make or accept one.
#[tokio::test]
async fn sharing_is_by_invitation() {
    use notekpr_core::invitation::{self, Invitee};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Family").await;
    let list = |u: &User| {
        let api = u.api.clone();
        async move { api.get::<InvitationsResponse>("/invitations").await }
    };
    let mut wb = Ws::connect(&srv.ws, bob.api.token.as_ref().unwrap()).await;
    let mut wa = Ws::connect(&srv.ws, alice.api.token.as_ref().unwrap()).await;
    let told = |m: &ServerMessage| match m {
        ServerMessage::UserEvent {
            event: UserEventKind::InvitationsChanged,
        } => Some(()),
        _ => None,
    };

    // An address with an account and one without: the same answer.
    let to_bob = alice
        .invite(&v, None, "Bob@Example.com ", Role::Editor)
        .await
        .unwrap();
    let to_nobody = alice
        .invite(&v, None, "nobody@example.com", Role::Editor)
        .await
        .unwrap();
    for i in [&to_bob, &to_nobody] {
        assert!(i.user.is_none() && i.accepted.is_none());
    }
    assert_eq!(to_bob.email.as_deref(), Some("bob@example.com"));
    wb.until(told).await;
    // (The owners hear of both.)
    wa.until(told).await;
    wa.until(told).await;
    // Bob sees who invited him, never what to (its name is encrypted).
    let got = list(&bob).await;
    assert!(got.sent.is_empty());
    let [r] = &got.received[..] else {
        panic!("one invitation: {got:?}")
    };
    assert_eq!(r.id, to_bob.id);
    assert_eq!(r.from.id, alice.id);
    assert_eq!(r.from.email.as_deref(), Some("alice@example.com"));
    assert!(!r.accepted);
    assert_eq!(r.verified_inviter(None), Some(alice.account.public()));
    // Carol isn't invited: nothing, and she can't answer for Bob.
    assert!(list(&carol).await.received.is_empty());
    let sig = invitation::sign_acceptance(&carol.account, &r.terms().unwrap(), &carol.id);
    let accept_path = format!("/invitations/{}/accept", to_bob.id);
    let body = AcceptInvitationRequest {
        signature: sig,
        pq_signature: None,
    };
    assert_eq!(
        carol
            .api
            .status(Method::POST, &accept_path, Some(&body))
            .await,
        404
    );
    // The owners see both, unanswered.
    let sent = list(&alice).await.sent;
    assert_eq!(sent.len(), 2);

    // Nobody joins without having accepted.
    let add = |u: &User, invitation_id: Option<String>| AddMemberRequest {
        user_id: u.id.clone(),
        role: Role::Editor,
        key_envelope: None,
        log_entry: None,
        invitation_id,
    };
    let members = format!("/vaults/{v}/members");
    assert_eq!(
        alice
            .api
            .status(Method::POST, &members, Some(&add(&bob, None)))
            .await,
        400
    );
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &members,
                Some(&add(&bob, Some(to_bob.id.clone())))
            )
            .await,
        409
    );

    // Declining: gone for Bob; the owners aren't told and see it unanswered.
    let decline = format!("/invitations/{}/decline", to_bob.id);
    assert_eq!(
        bob.api.status::<()>(Method::POST, &decline, None).await,
        204
    );
    wb.until(told).await;
    wa.expect_silence(300).await;
    assert!(list(&bob).await.received.is_empty());
    let still = list(&alice).await.sent;
    assert!(
        still
            .iter()
            .any(|i| i.id == to_bob.id && i.accepted.is_none())
    );
    // Not again while it waits (Bob isn't asked twice), nor accepted now.
    assert_eq!(
        alice
            .invite(&v, None, "bob@example.com", Role::Viewer)
            .await
            .unwrap_err()
            .0,
        409
    );
    assert_eq!(bob.accept(&to_bob.id).await.unwrap_err().0, 404);
    // Cancelled: it ends for everyone; then a new one may go.
    let cancel = format!("/vaults/{v}/invitations/{}", to_bob.id);
    assert_eq!(
        alice.api.status::<()>(Method::DELETE, &cancel, None).await,
        204
    );
    assert_eq!(
        alice.api.status::<()>(Method::DELETE, &cancel, None).await,
        404
    );
    assert!(list(&alice).await.sent.iter().all(|i| i.id != to_bob.id));

    // Accepting is signed with the key the owner's app wraps to.
    let inv = alice
        .invite(&v, None, "bob@example.com", Role::Editor)
        .await
        .unwrap();
    let r = list(&bob).await.received.remove(0);
    let path = format!("/invitations/{}/accept", inv.id);
    for forged in [
        invitation::sign_acceptance(&carol.account, &r.terms().unwrap(), &bob.id),
        invitation::sign_acceptance(&bob.account, &r.terms().unwrap(), &carol.id),
        vec![0; 64],
    ] {
        let body = AcceptInvitationRequest {
            signature: forged,
            pq_signature: None,
        };
        assert_eq!(bob.api.status(Method::POST, &path, Some(&body)).await, 400);
    }
    bob.accept(&inv.id).await.unwrap();
    wa.until(told).await;
    let accepted = list(&alice)
        .await
        .sent
        .into_iter()
        .find(|i| i.id == inv.id)
        .unwrap();
    let a = accepted.accepted.as_ref().unwrap();
    assert_eq!(a.user.id, bob.id);
    let key = a.user.account_key.as_ref().unwrap().verify().unwrap();
    assert_eq!(key, bob.account.public());
    assert!(invitation::verify_acceptance(
        &key,
        None,
        &accepted.terms().unwrap(),
        &bob.id,
        &a.signature,
        None,
    ));
    assert!(list(&bob).await.received[0].accepted);
    // Added as invited, by its id: not as another role, not someone else.
    let mut wrong = add(&bob, Some(inv.id.clone()));
    wrong.role = Role::Admin;
    assert_eq!(
        alice.api.status(Method::POST, &members, Some(&wrong)).await,
        400
    );
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &members,
                Some(&add(&carol, Some(inv.id.clone())))
            )
            .await,
        409
    );
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &members,
                Some(&add(&bob, Some(inv.id.clone())))
            )
            .await,
        201
    );
    // Done: it ends for both.
    assert!(list(&bob).await.received.is_empty());
    assert!(list(&alice).await.sent.iter().all(|i| i.id != inv.id));
    alice.keyrings.remove(&v);

    // Bob is someone Alice shares with now: invited by account too, and
    // suggested. Carol isn't: she is invited by her address only.
    let by_account = |to: &str, role: Role| {
        let id = random_id();
        let created_at = notekpr_core::now_ms();
        let signature = invitation::sign(
            &alice.account,
            &invitation_terms(
                &id,
                &v,
                None,
                &alice.id,
                Invitee::User(to),
                &role,
                created_at,
            ),
        );
        CreateInvitationRequest {
            id,
            object_id: None,
            user_id: Some(to.into()),
            email: None,
            role,
            created_at,
            signature,
            with_comments: false,
            pq_signature: None,
        }
    };
    let invitations = format!("/vaults/{v}/invitations");
    let status = |req: CreateInvitationRequest| {
        let api = alice.api.clone();
        let path = invitations.clone();
        async move { api.status(Method::POST, &path, Some(&req)).await }
    };
    assert_eq!(status(by_account(&carol.id, Role::Editor)).await, 404);
    assert_eq!(status(by_account(&bob.id, Role::Editor)).await, 409);
    assert_eq!(status(by_account(&alice.id, Role::Editor)).await, 400);
    let found: Vec<PublicUser> = alice.api.get("/users/search?q=bo").await;
    assert_eq!(found.len(), 1);
    let found: Vec<PublicUser> = alice.api.get("/users/search?q=ca").await;
    assert!(found.is_empty());
    // Owners are made from members; nobody is invited as one.
    assert_eq!(status(by_account(&bob.id, Role::Owner)).await, 400);
    // Signed by the inviter, about now.
    let mut forged = by_account(&bob.id, Role::Viewer);
    forged.role = Role::Editor;
    assert_eq!(status(forged).await, 400);
    let mut late = by_account(&bob.id, Role::Viewer);
    late.created_at -= 2 * invitation::CLOCK_SKEW_MS;
    assert_eq!(status(late).await, 400);
    // Members don't invite.
    let to_carol = |by: &User| {
        let (api, account, id) = (by.api.clone(), by.account.clone(), by.id.clone());
        let v = v.clone();
        async move {
            let inv = random_id();
            let created_at = notekpr_core::now_ms();
            let role = Role::Viewer;
            let signature = invitation::sign(
                &account,
                &invitation_terms(
                    &inv,
                    &v,
                    None,
                    &id,
                    Invitee::Email("carol@example.com"),
                    &role,
                    created_at,
                ),
            );
            api.status(
                Method::POST,
                &format!("/vaults/{v}/invitations"),
                Some(&CreateInvitationRequest {
                    id: inv,
                    object_id: None,
                    user_id: None,
                    email: Some("carol@example.com".into()),
                    role,
                    created_at,
                    signature,
                    with_comments: false,
                    pq_signature: None,
                }),
            )
            .await
        }
    };
    assert_eq!(to_carol(&bob).await, 403);

    // Someone without an account yet sees theirs once they have one.
    let erin_inv = alice
        .invite(&v, None, "erin@example.com", Role::Viewer)
        .await
        .unwrap();
    let erin = new_user(&srv.base, "erin").await;
    assert_eq!(list(&erin).await.received[0].id, erin_inv.id);

    // Limits: how many wait at once, how many go out a day.
    srv.set(InstanceSettingsUpdate {
        invitations_pending: Some(Limit::Max(3)),
        ..Default::default()
    })
    .await;
    // (nobody@, erin@ wait; one more fits.)
    assert_eq!(to_carol(&alice).await, 201);
    let full = alice
        .invite(&v, None, "frank@example.com", Role::Viewer)
        .await
        .unwrap_err();
    assert_eq!(full.0, 403);
    assert!(full.1.contains(ERROR_LIMIT_REACHED));
    srv.set(InstanceSettingsUpdate {
        invitations_pending: Some(Limit::Unlimited),
        invitations_per_day: Some(Limit::Max(5)),
        ..Default::default()
    })
    .await;
    // Five went out today (cancelled and done ones count).
    assert_eq!(
        alice
            .invite(&v, None, "frank@example.com", Role::Viewer)
            .await
            .unwrap_err()
            .0,
        403
    );

    // Expired: gone for everyone, and the address forgotten.
    let later = notekpr_core::now_ms() + 15 * 24 * 3600 * 1000;
    notekpr_server::repo::invitations::expire(&srv.state.db, later)
        .await
        .unwrap();
    assert!(list(&alice).await.sent.is_empty());
    assert!(list(&erin).await.received.is_empty());
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM invitations WHERE email IS NOT NULL")
        .fetch_one(&srv.state.db)
        .await
        .unwrap();
    assert_eq!(kept, 0);
}

/// A note is shared by invitation too, once sharing started; and someone
/// who stops being an owner leaves no invitation of theirs behind.
#[tokio::test]
async fn notes_are_shared_by_invitation_and_owners_invitations_end_with_them() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_signed_vault("Signed").await;

    // Not before sharing started (a fresh key), nor as admin.
    assert_eq!(
        alice
            .invite(&v, Some("n"), "carol@example.com", Role::Viewer)
            .await
            .unwrap_err()
            .0,
        409
    );
    let ring = share_note_started(&alice, &v, "n").await;
    assert_eq!(
        alice
            .invite(&v, Some("n"), "carol@example.com", Role::Admin)
            .await
            .unwrap_err()
            .0,
        400
    );
    let (inv, carol_pub) = note_invitation_accepted(&alice, &v, "n", &carol, Role::Viewer).await;
    // Someone invited to the vault isn't added to the note with it.
    let path = format!("/vaults/{v}/objects/n/shares");
    let entry = alice
        .sign_next(
            &v,
            notekpr_core::memberlog::LogBody::Share {
                object_id: "n".into(),
                member: notekpr_core::memberlog::LogMember::new(
                    &carol.id,
                    Role::Viewer,
                    &carol.account.public(),
                ),
            },
        )
        .await;
    let req = |invitation_id: Option<String>| AddObjectShareRequest {
        user_id: carol.id.clone(),
        role: Role::Viewer,
        envelope: notekpr_core::engine::object_share_envelope(
            &ring,
            "n",
            &carol_pub,
            &notekpr_core::engine::KemKeys::none(),
        )
        .unwrap(),
        log_entry: Some(entry.clone()),
        invitation_id,
    };
    assert_eq!(
        alice
            .api
            .status(Method::POST, &path, Some(&req(None)))
            .await,
        400
    );
    assert_eq!(
        alice
            .api
            .status(Method::POST, &path, Some(&req(Some(inv))))
            .await,
        201
    );

    // Bob becomes an owner and invites Dave; once he isn't one any more,
    // his invitation ends.
    alice.keyrings.remove(&v);
    alice.load_keys(&v).await.unwrap();
    assert_eq!(add_signed(&alice, &v, &bob, Role::Editor).await, 201);
    assert_eq!(set_role(&alice, &v, &bob, Role::Owner).await, 204);
    let mut bob = bob;
    bob.load_keys(&v).await.unwrap();
    let dave_inv = bob
        .invite(&v, None, "dave@example.com", Role::Viewer)
        .await
        .unwrap();
    assert!(
        alice
            .api
            .get::<InvitationsResponse>("/invitations")
            .await
            .sent
            .iter()
            .any(|i| i.id == dave_inv.id)
    );
    assert_eq!(set_role(&alice, &v, &bob, Role::Editor).await, 204);
    assert!(
        alice
            .api
            .get::<InvitationsResponse>("/invitations")
            .await
            .sent
            .is_empty()
    );
}

/// Give note `o` some content and start sharing it (a fresh key), as an
/// owner's app does before inviting anyone to it.
async fn share_note_started(owner: &User, v: &str, o: &str) -> keys::VaultKeyring {
    let note = NoteDoc::new();
    let u = note.set_text("shared").unwrap();
    let head = owner
        .push(v, vec![owner.encrypt_update(v, o, &u)])
        .await
        .unwrap()
        .head_seq;
    let (ring, req) = notekpr_core::engine::start_sharing(
        owner.ring(v),
        o,
        &notekpr_core::engine::ObjectMeta::titled("Shared"),
        &note.encode_state(),
        head,
    )
    .unwrap();
    let _: () = owner
        .api
        .put(&format!("/vaults/{v}/objects/{o}/key"), &req)
        .await;
    ring
}
