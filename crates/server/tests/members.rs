//! Members and their keys (docs/protocol.md §5, §5.2, §5.4): the
//! owner-signed membership log, owners, signed content and key grants, and
//! renewing keys when someone leaves.

use crate::common::*;
use notekpr_core::crypto::Purpose;
use notekpr_core::doc::NoteDoc;
use notekpr_core::engine::VaultMeta;
use notekpr_core::keys;
use notekpr_core::protocol::*;
use notekpr_core::random_id;
use reqwest::Method;

#[tokio::test]
async fn membership_changes_carry_owner_signed_log_entries() {
    use notekpr_core::memberlog::{LogBody, LogEntry, LogMember, LogState, key_commitment};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_signed_vault("Signed").await;
    let log = alice.member_log(&v).await;
    assert_eq!(log.len(), 1);
    let s = LogState::verify(&v, &alice.account.public(), &log).unwrap();
    assert_eq!(s.check_key(1, alice.ring(&v).get(1).unwrap()), Ok(true));
    // Members only.
    let st = bob
        .api
        .status::<()>(Method::GET, &format!("/vaults/{v}/log"), None)
        .await;
    assert_eq!(st, 404);

    let (invitation, _) = alice
        .invited_and_accepted(&v, None, &bob.id, Role::Editor)
        .await
        .unwrap();
    let add = |entry: Option<LogEntry>, role: Role| AddMemberRequest {
        user_id: bob.id.clone(),
        role,
        key_envelope: None,
        log_entry: entry,
        invitation_id: Some(invitation.clone()),
    };
    let members = format!("/vaults/{v}/members");
    let bob_member = LogMember::new(&bob.id, Role::Editor, &bob.account.public());
    // Unsigned, mismatching, someone else's or forged entries are refused.
    assert_eq!(
        alice
            .api
            .status(Method::POST, &members, Some(&add(None, Role::Editor)))
            .await,
        409
    );
    let e = alice
        .sign_next(
            &v,
            LogBody::Add {
                member: bob_member.clone(),
            },
        )
        .await;
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &members,
                Some(&add(Some(e.clone()), Role::Viewer))
            )
            .await,
        400,
        "the entry says editor"
    );
    let by_carol = LogEntry::sign(
        &carol.account,
        &alice.id,
        &v,
        log.last(),
        LogBody::Add {
            member: bob_member.clone(),
        },
        1,
    );
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &members,
                Some(&add(Some(by_carol), Role::Editor))
            )
            .await,
        400,
        "not signed by the owner's key"
    );
    let swapped = LogMember::new(&bob.id, Role::Editor, &carol.account.public());
    let e2 = alice.sign_next(&v, LogBody::Add { member: swapped }).await;
    assert_eq!(
        alice
            .api
            .status(Method::POST, &members, Some(&add(Some(e2), Role::Editor)))
            .await,
        400,
        "not bob's key"
    );
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &members,
                Some(&add(Some(e.clone()), Role::Editor))
            )
            .await,
        201
    );
    // An entry that doesn't continue the log (signed against an old head).
    let stale = LogEntry::sign(
        &alice.account,
        &alice.id,
        &v,
        log.last(),
        LogBody::Role {
            user_id: bob.id.clone(),
            role: Role::Viewer,
        },
        1,
    );
    let role_path = format!("/vaults/{v}/members/{}", bob.id);
    assert_eq!(
        alice
            .api
            .status(
                Method::PATCH,
                &role_path,
                Some(&UpdateMemberRequest {
                    role: Role::Viewer,
                    log_entry: Some(stale)
                }),
            )
            .await,
        409
    );
    let e = alice
        .sign_next(
            &v,
            LogBody::Role {
                user_id: bob.id.clone(),
                role: Role::Viewer,
            },
        )
        .await;
    assert_eq!(
        alice
            .api
            .status(
                Method::PATCH,
                &role_path,
                Some(&UpdateMemberRequest {
                    role: Role::Viewer,
                    log_entry: Some(e)
                }),
            )
            .await,
        204
    );

    // Rotation needs its entry with the new key's commitment.
    let mut ring = alice.ring(&v).clone();
    let ms: Vec<MemberInfo> = alice.api.get(&members).await;
    let mut req = notekpr_core::engine::rotate(
        &mut ring,
        &ms,
        &VaultMeta::named("S"),
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let st = alice
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/keys/rotate"),
            Some(&req),
        )
        .await;
    assert_eq!(st, 409, "unsigned rotation");
    req.log_entry = Some(
        alice
            .sign_next(
                &v,
                LogBody::Rotate {
                    epoch: 2,
                    key_commit: key_commitment(&v, 2, ring.get(2).unwrap()),
                },
            )
            .await,
    );
    let st = alice
        .api
        .status(
            Method::POST,
            &format!("/vaults/{v}/keys/rotate"),
            Some(&req),
        )
        .await;
    assert_eq!(st, 204);

    // Bob may leave with or without an entry; the owner removes only with one.
    let leave = bob
        .sign_next(
            &v,
            LogBody::Leave {
                user_id: bob.id.clone(),
            },
        )
        .await;
    let st = bob
        .api
        .status(
            Method::DELETE,
            &role_path,
            Some(&RemoveMemberRequest {
                log_entry: Some(leave),
                ..Default::default()
            }),
        )
        .await;
    assert_eq!(st, 204);
    let log = alice.member_log(&v).await;
    let s = LogState::verify(&v, &alice.account.public(), &log).unwrap();
    assert!(s.member(&bob.id).is_none());
    assert_eq!(s.epoch, 2);
    assert_eq!(s.check_key(2, ring.get(2).unwrap()), Ok(true));

    // Something added before it has keys (an agent, now: people accept
    // invitations with theirs) is pinned later (`Rekey`).
    let agent: CreateAgentResponse = alice
        .api
        .post(
            "/agents",
            &CreateAgentRequest {
                name: "Dana".into(),
            },
        )
        .await;
    let dana = agent.agent.id;
    let e = alice
        .sign_next(
            &v,
            LogBody::Add {
                member: LogMember::pending(&dana, Role::Editor),
            },
        )
        .await;
    let req = AddMemberRequest {
        user_id: dana.clone(),
        role: Role::Editor,
        key_envelope: None,
        log_entry: Some(e),
        invitation_id: None,
    };
    assert_eq!(
        alice.api.status(Method::POST, &members, Some(&req)).await,
        201
    );
}

#[tokio::test]
async fn owners_are_equal_and_a_vault_keeps_one() {
    use notekpr_core::memberlog::{LogBody, LogState};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let v = alice.create_signed_vault("Family").await;
    for u in [&bob, &carol] {
        assert_eq!(add_signed(&alice, &v, u, Role::Editor).await, 201);
    }
    let owner_of = |u: &User| {
        let (api, v) = (u.api.clone(), v.clone());
        async move { api.get::<VaultInfo>(&format!("/vaults/{v}")).await.owner_id }
    };

    // Owners are made from members, with their own entry, by an owner.
    let bob_path = format!("/vaults/{v}/members/{}", bob.id);
    let wrong = alice
        .sign_next(
            &v,
            LogBody::Role {
                user_id: bob.id.clone(),
                role: Role::Owner,
            },
        )
        .await;
    let req = UpdateMemberRequest {
        role: Role::Owner,
        log_entry: Some(wrong),
    };
    assert_eq!(
        alice.api.status(Method::PATCH, &bob_path, Some(&req)).await,
        400
    );
    assert_eq!(set_role(&carol, &v, &bob, Role::Owner).await, 403);
    assert_eq!(set_role(&alice, &v, &bob, Role::Owner).await, 204);
    assert_eq!(
        set_role(&alice, &v, &bob, Role::Owner).await,
        409,
        "one already"
    );
    bob.load_keys(&v).await.unwrap();

    // Bob signs as an owner: he changes roles, rotates keys, demotes Alice
    // (owners are equal) — and the vault is his then.
    assert_eq!(set_role(&bob, &v, &carol, Role::Viewer).await, 204);
    bob.rotate_signed(&v).await;
    assert_eq!(owner_of(&carol).await, alice.id);
    assert_eq!(set_role(&bob, &v, &alice, Role::Editor).await, 204);
    assert_eq!(owner_of(&carol).await, bob.id);
    assert_eq!(set_role(&alice, &v, &carol, Role::Editor).await, 403);

    // The last owner neither leaves, nor demotes themselves, nor goes with
    // their account while others are in the vault.
    let leave = bob
        .sign_next(
            &v,
            LogBody::Leave {
                user_id: bob.id.clone(),
            },
        )
        .await;
    let st = bob
        .api
        .status(
            Method::DELETE,
            &bob_path,
            Some(&RemoveMemberRequest {
                log_entry: Some(leave),
                ..Default::default()
            }),
        )
        .await;
    assert_eq!(st, 400);
    assert_eq!(set_role(&bob, &v, &bob, Role::Editor).await, 400);
    let (st, msg) = bob
        .api
        .call::<(), serde_json::Value>(Method::DELETE, "/me", None)
        .await
        .unwrap_err();
    assert_eq!(st, 409);
    assert!(msg.contains("last owner of 1 vault"), "{msg}");

    // With Alice an owner again, Bob's account goes and the vault stays,
    // Alice's; her app then signs that he is gone. The log still verifies
    // from her, its creator.
    assert_eq!(set_role(&bob, &v, &alice, Role::Owner).await, 204);
    assert_eq!(bob.api.status::<()>(Method::DELETE, "/me", None).await, 204);
    assert_eq!(owner_of(&alice).await, alice.id);
    let gone = alice
        .sign_next(
            &v,
            LogBody::Remove {
                user_id: bob.id.clone(),
            },
        )
        .await;
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &format!("/vaults/{v}/log"),
                Some(&AppendLogRequest { entry: gone })
            )
            .await,
        204
    );
    let s = LogState::verify(&v, &alice.account.public(), &alice.member_log(&v).await).unwrap();
    assert_eq!(
        s.owners().map(|m| m.user_id.clone()).collect::<Vec<_>>(),
        vec![alice.id.clone()]
    );
    assert!(s.member(&carol.id).is_some() && s.member(&bob.id).is_none());
}

#[tokio::test]
async fn note_keys_say_which_owner_signed_them() {
    use notekpr_core::engine;
    use notekpr_core::memberlog::{self, LogBody, LogMember};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let dave = new_user(&srv.base, "dave").await;
    let v = alice.create_signed_vault("Family").await;
    assert_eq!(add_signed(&alice, &v, &bob, Role::Editor).await, 201);
    // Owners are made in the log only.
    let st = alice
        .api
        .status(
            Method::PATCH,
            &format!("/vaults/{v}/members/{}", bob.id),
            Some(&UpdateMemberRequest {
                role: Role::Owner,
                log_entry: None,
            }),
        )
        .await;
    assert_eq!(st, 409);
    assert_eq!(set_role(&alice, &v, &bob, Role::Owner).await, 204);
    bob.load_keys(&v).await.unwrap();

    // Bob shares a note, signing Dave's key for it.
    let note = NoteDoc::new();
    let u = note.set_text("shared").unwrap();
    let head = bob
        .push(&v, vec![bob.encrypt_update(&v, "n1", &u)])
        .await
        .unwrap()
        .head_seq;
    let (ring, req) = engine::start_sharing(
        bob.ring(&v),
        "n1",
        &engine::ObjectMeta::titled("Shared"),
        &note.encode_state(),
        head,
    )
    .unwrap();
    let _: () = bob
        .api
        .put(&format!("/vaults/{v}/objects/n1/key"), &req)
        .await;
    let public: PublicUser = dave.public();
    let mut envelope =
        engine::object_share_envelope(&ring, "n1", &public, &notekpr_core::engine::KemKeys::none())
            .unwrap();
    let (epoch, key) = ring.current().unwrap();
    envelope.signature = Some(memberlog::sign_note_grant(
        &bob.account,
        &v,
        "n1",
        &dave.id,
        epoch,
        key,
    ));
    let entry = bob
        .sign_next(
            &v,
            LogBody::Share {
                object_id: "n1".into(),
                member: LogMember::new(&dave.id, Role::Editor, &dave.account.public()),
            },
        )
        .await;
    let _: ObjectShareInfo = bob
        .api
        .post(
            &format!("/vaults/{v}/objects/n1/shares"),
            &AddObjectShareRequest {
                user_id: dave.id.clone(),
                role: Role::Editor,
                envelope,
                log_entry: Some(entry),
                invitation_id: Some(
                    bob.invited_and_accepted(&v, Some("n1"), &dave.id, Role::Editor)
                        .await
                        .unwrap()
                        .0,
                ),
            },
        )
        .await;
    let keys: ObjectKeysResponse = dave.api.get(&format!("/vaults/{v}/objects/n1/keys")).await;
    let mine = keys.envelopes.last().unwrap();
    assert_eq!(mine.signed_by.as_deref(), Some(bob.id.as_str()));
    assert!(memberlog::verify_note_grant(
        &bob.account.public(),
        None,
        &v,
        "n1",
        &dave.id,
        mine.epoch,
        key,
        mine.signature.as_deref().unwrap(),
        None,
    ));
}

#[tokio::test]
async fn an_existing_vault_starts_its_log_with_a_checkpoint() {
    use notekpr_core::memberlog::{LogBody, LogEntry, LogMember, LogState, key_commitment};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let v = alice.create_vault("Old").await;
    alice.share(&v, &bob.id, Role::Viewer).await.unwrap();
    let log_path = format!("/vaults/{v}/log");
    let checkpoint = |members: Vec<LogMember>| {
        LogEntry::sign(
            &alice.account,
            &alice.id,
            &v,
            None,
            LogBody::Checkpoint {
                members,
                epoch: 1,
                key_commit: key_commitment(&v, 1, alice.ring(&v).get(1).unwrap()),
            },
            1,
        )
    };
    let me = LogMember::new(&alice.id, Role::Owner, &alice.account.public());
    let bob_m = LogMember::new(&bob.id, Role::Viewer, &bob.account.public());
    // It must list exactly the members, with their roles and keys.
    for wrong in [
        vec![me.clone()],
        vec![
            me.clone(),
            LogMember::new(&bob.id, Role::Editor, &bob.account.public()),
        ],
    ] {
        let st = alice
            .api
            .status(
                Method::POST,
                &log_path,
                Some(&AppendLogRequest {
                    entry: checkpoint(wrong),
                }),
            )
            .await;
        assert_eq!(st, 400);
    }
    let entry = checkpoint(vec![me.clone(), bob_m.clone()]);
    let st = bob
        .api
        .status(
            Method::POST,
            &log_path,
            Some(&AppendLogRequest {
                entry: entry.clone(),
            }),
        )
        .await;
    assert_eq!(st, 403, "owner only");
    let st = alice
        .api
        .status(
            Method::POST,
            &log_path,
            Some(&AppendLogRequest {
                entry: entry.clone(),
            }),
        )
        .await;
    assert_eq!(st, 204);
    let st = alice
        .api
        .status(Method::POST, &log_path, Some(&AppendLogRequest { entry }))
        .await;
    assert_eq!(st, 409, "only once");
    let s = LogState::verify(&v, &alice.account.public(), &alice.member_log(&v).await).unwrap();
    assert!(s.vouches_for(&bob.id, Role::Viewer, &bob.account.public()));
    // From now on unsigned changes are refused.
    assert_eq!(alice.remove(&v, &bob.id).await, 409);
}

#[tokio::test]
async fn a_new_vault_requires_signed_changes_from_its_start() {
    use notekpr_core::memberlog::{LogBody, LogEntry};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let meta = VaultMeta::named("Signed");
    // Only a requirement from 0 may come with the creation: else nothing
    // is made.
    let (mut req, _) = notekpr_core::engine::new_vault(
        &alice.account,
        &alice.id,
        &meta,
        1,
        &notekpr_core::engine::KemKeys::none(),
        false,
    )
    .unwrap();
    req.signed_from_start = Some(LogEntry::sign(
        &alice.account,
        &alice.id,
        &req.id,
        req.log_entry.as_ref(),
        LogBody::RequireSigned { from_seq: 5 },
        1,
    ));
    let st = alice.api.status(Method::POST, "/vaults", Some(&req)).await;
    assert_eq!(st, 400);
    assert_eq!(
        alice
            .api
            .status::<()>(Method::GET, &format!("/vaults/{}", req.id), None)
            .await,
        404
    );

    // As the apps make it: the requirement is stored with it, before any
    // content.
    let (req, ring) = notekpr_core::engine::new_vault(
        &alice.account,
        &alice.id,
        &meta,
        1,
        &notekpr_core::engine::KemKeys::none(),
        false,
    )
    .unwrap();
    let v = req.id.clone();
    let _: VaultInfo = alice.api.post("/vaults", &req).await;
    alice.keyrings.insert(v.clone(), ring);
    let log: MemberLogResponse = alice.api.get(&format!("/vaults/{v}/log")).await;
    assert_eq!(log.entries.len(), 2);
    assert_eq!(log.entries[1].body, LogBody::RequireSigned { from_seq: 0 });
    let u = alice.encrypt_update(&v, "n1", &NoteDoc::new().set_text("first").unwrap());
    let r = alice.push(&v, vec![u]).await.unwrap();
    let codes: Vec<&str> = r.rejected.iter().map(|x| x.code.as_str()).collect();
    assert_eq!(
        codes,
        vec![REJECT_UNSIGNED],
        "not even its first change unsigned"
    );
}

#[tokio::test]
async fn signed_content_is_required_once_the_log_says_so() {
    use notekpr_core::memberlog::{self, LogBody};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let v = alice.create_signed_vault("Signed").await;
    let note = NoteDoc::new();
    let mut u = alice.encrypt_update(&v, "n1", &note.set_text("before").unwrap());
    // Before the requirement unsigned content is stored.
    assert!(
        alice
            .push(&v, vec![u.clone()])
            .await
            .unwrap()
            .rejected
            .is_empty()
    );

    let log_path = format!("/vaults/{v}/log");
    let too_far = alice
        .sign_next(&v, LogBody::RequireSigned { from_seq: 99 })
        .await;
    let st = alice
        .api
        .status(
            Method::POST,
            &log_path,
            Some(&AppendLogRequest { entry: too_far }),
        )
        .await;
    assert_eq!(st, 400, "from_seq can't be in the future");
    let entry = alice
        .sign_next(&v, LogBody::RequireSigned { from_seq: 1 })
        .await;
    let st = alice
        .api
        .status(Method::POST, &log_path, Some(&AppendLogRequest { entry }))
        .await;
    assert_eq!(st, 204);

    // Unsigned, or signed with someone else's key: refused alone.
    u = alice.encrypt_update(&v, "n1", &note.set_text("after").unwrap());
    let mut forged = u.clone();
    forged.client_update_id = random_id();
    forged.signature = Some(memberlog::sign_update(
        &bob.account,
        &v,
        "n1",
        &forged.payload,
    ));
    let mut good = u.clone();
    good.client_update_id = random_id();
    good.signature = Some(memberlog::sign_update(
        &alice.account,
        &v,
        "n1",
        &good.payload,
    ));
    let r = alice.push(&v, vec![u, forged, good.clone()]).await.unwrap();
    let codes: Vec<&str> = r.rejected.iter().map(|x| x.code.as_str()).collect();
    assert_eq!(codes, vec![REJECT_UNSIGNED, REJECT_BAD_SIGNATURE]);
    assert_eq!(r.results.len(), 1);
    // The signature is handed out with the update.
    let ch: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let last = ch.updates.last().unwrap();
    assert_eq!(last.signature.as_deref(), good.signature.as_deref());

    // Snapshots too, over what they cover.
    let ring = alice.ring(&v).clone();
    let payload = ring
        .encrypt(Purpose::Snapshot, "n1", &note.encode_state())
        .unwrap();
    let mut snap = CreateSnapshotRequest {
        snapshot_id: random_id(),
        covers_seq: ch.head_seq,
        payload: payload.clone(),
        signature: None,
        carries: false,
    };
    let path = format!("/vaults/{v}/objects/n1/snapshots");
    assert_eq!(
        alice.api.status(Method::POST, &path, Some(&snap)).await,
        409
    );
    snap.signature = Some(memberlog::sign_snapshot(
        &alice.account,
        &v,
        "n1",
        ch.head_seq - 1,
        &payload,
    ));
    assert_eq!(
        alice.api.status(Method::POST, &path, Some(&snap)).await,
        400,
        "covers something else"
    );
    snap.signature = Some(memberlog::sign_snapshot(
        &alice.account,
        &v,
        "n1",
        ch.head_seq,
        &payload,
    ));
    assert_eq!(
        alice.api.status(Method::POST, &path, Some(&snap)).await,
        201
    );
}

/// R3: the owner signs each note key given to someone a note is shared
/// with; the server keeps the signature with that key and hands it out.
#[tokio::test]
async fn note_key_grants_carry_the_owners_signature() {
    use notekpr_core::{engine, memberlog};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let carol = new_user(&srv.base, "carol").await;
    let rita = new_user(&srv.base, "rita").await;
    let v = alice.create_vault("Home").await;
    let note = NoteDoc::new();
    let first = note.set_text("plans").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n", &first)])
        .await
        .unwrap();
    let head: ChangesResponse = alice.api.get(&format!("/vaults/{v}/changes?since=0")).await;
    let (doc, start) = engine::start_sharing(
        alice.ring(&v),
        "n",
        &engine::ObjectMeta::titled("Plans"),
        &note.encode_state(),
        head.head_seq,
    )
    .unwrap();
    put_key(&alice, &v, "n", &start).await.unwrap();
    let carol_pub: PublicUser = carol.public();
    let rita_pub: PublicUser = rita.public();
    let share = |who: &PublicUser, signed: bool| {
        let mut env =
            engine::object_share_envelope(&doc, "n", who, &notekpr_core::engine::KemKeys::none())
                .unwrap();
        if signed {
            let (epoch, key) = doc.current().unwrap();
            env.signature = Some(memberlog::sign_note_grant(
                &alice.account,
                &v,
                "n",
                &who.id,
                epoch,
                key,
            ));
        }
        AddObjectShareRequest {
            user_id: who.id.clone(),
            role: Role::Editor,
            envelope: env,
            log_entry: None,
            invitation_id: None,
        }
    };
    let path = format!("/vaults/{v}/objects/n/shares");
    for (who, signed) in [(&carol_pub, true), (&rita_pub, false)] {
        let mut req = share(who, signed);
        let invited = alice
            .invited_and_accepted(&v, Some("n"), &who.id, Role::Editor)
            .await
            .unwrap();
        req.invitation_id = Some(invited.0);
        let _: ObjectShareInfo = alice.api.post(&path, &req).await;
    }
    let list: Vec<ObjectShareInfo> = alice.api.get(&path).await;
    let signed = |id: &str| list.iter().find(|s| s.user.id == id).unwrap().key_signed;
    assert!(signed(&carol.id) && !signed(&rita.id));

    // Carol checks her key against the owner's signature.
    let keys: ObjectKeysResponse = carol.api.get(&format!("/vaults/{v}/objects/n/keys")).await;
    let owner = alice.account.public();
    engine::object_keyring_for_recipient(
        &carol.account,
        &carol.id,
        &v,
        &keys,
        Some((&owner, None)),
    )
    .unwrap();
    // Rita's has none yet: not used, until the owner signs it.
    let keys: ObjectKeysResponse = rita.api.get(&format!("/vaults/{v}/objects/n/keys")).await;
    assert!(matches!(
        engine::object_keyring_for_recipient(
            &rita.account,
            &rita.id,
            &v,
            &keys,
            Some((&owner, None))
        ),
        Err(engine::EngineError::UnconfirmedKey)
    ));
    let grants = unsigned_grants(&alice, &v, &doc, &list);
    let sig_path = format!("/vaults/{v}/objects/n/keys/signatures");
    let req = SignGrantsRequest { grants };
    assert_eq!(
        rita.api.status(Method::PUT, &sig_path, Some(&req)).await,
        404,
        "owner only"
    );
    assert_eq!(
        alice.api.status(Method::PUT, &sig_path, Some(&req)).await,
        204
    );
    let keys: ObjectKeysResponse = rita.api.get(&format!("/vaults/{v}/objects/n/keys")).await;
    engine::object_keyring_for_recipient(&rita.account, &rita.id, &v, &keys, Some((&owner, None)))
        .unwrap();
    let list: Vec<ObjectShareInfo> = alice.api.get(&path).await;
    assert!(list.iter().all(|s| s.key_signed));
}

/// The grant signatures an owner adds for keys given before they were signed.
fn unsigned_grants(
    owner: &User,
    v: &str,
    doc: &keys::VaultKeyring,
    shares: &[ObjectShareInfo],
) -> Vec<GrantSignature> {
    let (epoch, key) = doc.current().unwrap();
    shares
        .iter()
        .filter(|s| !s.key_signed)
        .map(|s| GrantSignature {
            user_id: s.user.id.clone(),
            epoch,
            signature: notekpr_core::memberlog::sign_note_grant(
                &owner.account,
                v,
                "n",
                &s.user.id,
                epoch,
                key,
            ),
            pq_signature: None,
        })
        .collect()
}

#[tokio::test]
async fn a_rotation_can_leave_out_people_whose_key_changed_on_purpose() {
    use notekpr_core::engine;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let mut carol = new_user(&srv.base, "carol").await;
    let dave = new_user(&srv.base, "dave").await;
    let v = alice.create_vault("Home").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    alice.share(&v, &carol.id, Role::Editor).await.unwrap();
    // Dave isn't a member: one note is shared with him.
    let note = NoteDoc::new();
    let u = note.set_text("plans").unwrap();
    alice
        .push(&v, vec![alice.encrypt_update(&v, "n1", &u)])
        .await
        .unwrap();
    let (ring, req) = engine::start_sharing(
        alice.ring(&v),
        "n1",
        &engine::ObjectMeta::titled("Plans"),
        &note.encode_state(),
        1,
    )
    .unwrap();
    let _: () = alice
        .api
        .put(&format!("/vaults/{v}/objects/n1/key"), &req)
        .await;
    let dave_pub: PublicUser = dave.public();
    let share_dave = |ring: &keys::VaultKeyring| AddObjectShareRequest {
        user_id: dave.id.clone(),
        role: Role::Viewer,
        envelope: engine::object_share_envelope(
            ring,
            "n1",
            &dave_pub,
            &notekpr_core::engine::KemKeys::none(),
        )
        .unwrap(),
        log_entry: None,
        invitation_id: None,
    };
    let mut first = share_dave(&ring);
    first.invitation_id = Some(
        alice
            .invited_and_accepted(&v, Some("n1"), &dave.id, Role::Viewer)
            .await
            .unwrap()
            .0,
    );
    let _: ObjectShareInfo = alice
        .api
        .post(&format!("/vaults/{v}/objects/n1/shares"), &first)
        .await;

    // Carol's and Dave's keys changed: leaving them out unannounced is refused.
    let out = [carol.id.as_str(), dave.id.as_str()];
    assert_eq!(alice.rotate_leaving_out(&v, &out, false).await, 409);
    // Said on purpose, the key is renewed without them.
    let ok = alice.rotate_leaving_out(&v, &out, true).await;
    assert!((200..300).contains(&ok), "{ok}");
    let members: Vec<MemberInfo> = alice.api.get(&format!("/vaults/{v}/members")).await;
    let has_key = |id: &str| {
        members
            .iter()
            .find(|m| m.user.id == id)
            .unwrap()
            .has_current_key
    };
    assert!(has_key(&alice.id) && has_key(&bob.id) && !has_key(&carol.id));
    let recipients = |shares: &[ObjectShareInfo]| {
        shares
            .iter()
            .find(|s| s.user.id == dave.id)
            .unwrap()
            .has_current_key
    };
    let shares: Vec<ObjectShareInfo> = alice
        .api
        .get(&format!("/vaults/{v}/objects/n1/shares"))
        .await;
    assert!(!recipients(&shares));
    assert_eq!(
        carol.load_keys(&v).await,
        Ok(()),
        "Carol keeps the older key"
    );

    // Once verified, both get the key again: Carol as members do...
    let carol_pub: PublicUser = carol.public();
    let (epoch, key) = alice.ring(&v).current().unwrap();
    let pk = carol_pub.account_key.as_ref().unwrap().verify().unwrap();
    let _: () = alice
        .api
        .post(
            &format!("/vaults/{v}/keys/grant"),
            &GrantKeysRequest {
                envelopes: vec![KeyEnvelope {
                    user_id: carol.id.clone(),
                    epoch,
                    envelope: keys::wrap_vault_key(
                        key,
                        &v,
                        epoch,
                        &carol.id,
                        notekpr_core::keys::Recipient::X25519(&pk.enc_public),
                    )
                    .unwrap(),
                    signature: None,
                    signed_by: None,
                    pq_signature: None,
                }],
            },
        )
        .await;
    let members: Vec<MemberInfo> = alice.api.get(&format!("/vaults/{v}/members")).await;
    assert!(
        members
            .iter()
            .find(|m| m.user.id == carol.id)
            .unwrap()
            .has_current_key
    );
    // ...and Dave by sharing the note with him again.
    let vk: VaultKeysResponse = alice.api.get(&format!("/vaults/{v}/keys")).await;
    let rings = engine::object_keyrings(alice.ring(&v), &vk);
    let _: ObjectShareInfo = alice
        .api
        .post(
            &format!("/vaults/{v}/objects/n1/shares"),
            &share_dave(&rings["n1"]),
        )
        .await;
    let shares: Vec<ObjectShareInfo> = alice
        .api
        .get(&format!("/vaults/{v}/objects/n1/shares"))
        .await;
    assert!(recipients(&shares));
    // Someone who has the key can't be added twice.
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &format!("/vaults/{v}/objects/n1/shares"),
                Some(&share_dave(&rings["n1"]))
            )
            .await,
        409
    );
}

#[tokio::test]
async fn removing_someone_renews_the_key_in_the_same_request() {
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let mut bob = new_user(&srv.base, "bob").await;
    let mut carol = new_user(&srv.base, "carol").await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    alice.share(&v, &carol.id, Role::Editor).await.unwrap();
    bob.load_keys(&v).await.unwrap();
    carol.load_keys(&v).await.unwrap();
    let bob_member = format!("/vaults/{v}/members/{}", bob.id);

    // Never without the new key, nor with one that still goes to bob or
    // misses someone who stays: then nothing changes.
    assert_eq!(
        alice
            .api
            .status(
                Method::DELETE,
                &bob_member,
                Some(&RemoveMemberRequest::default())
            )
            .await,
        400
    );
    let (with_bob, _) = alice.rotation(&v, None, &[], true).await;
    let (mut without_carol, _) = alice.rotation(&v, Some(&bob.id), &[], true).await;
    without_carol.envelopes.retain(|e| e.user_id != carol.id);
    for rotation in [with_bob, without_carol] {
        let req = RemoveMemberRequest {
            log_entry: None,
            rotation: Some(rotation),
        };
        assert_eq!(
            alice
                .api
                .status(Method::DELETE, &bob_member, Some(&req))
                .await,
            409
        );
    }
    assert!(bob.load_keys(&v).await.is_ok());
    let info = vault_info(&alice, &v).await;
    assert_eq!((info.key_epoch, info.member_count), (1, 3));

    // With it, bob is out and what is written from now on is under a key he
    // never had: content under the old one is refused.
    assert_eq!(alice.remove(&v, &bob.id).await, 204);
    assert_eq!(bob.load_keys(&v).await, Err(404));
    let info = vault_info(&alice, &v).await;
    assert_eq!(
        (info.key_epoch, info.member_count, info.rotation_pending),
        (2, 2, false)
    );
    let stale = carol.encrypt_update(&v, "n", &NoteDoc::new().set_text("x").unwrap());
    assert_eq!(
        carol.push(&v, vec![stale]).await.unwrap().rejected[0].code,
        REJECT_STALE_KEY
    );
    carol.load_keys(&v).await.unwrap();
    assert_eq!(carol.ring(&v).current().unwrap().0, 2);

    // Members leave without a new key: only the owner makes one.
    let (rotation, _) = alice.rotation(&v, Some(&carol.id), &[], true).await;
    let leave = RemoveMemberRequest {
        log_entry: None,
        rotation: Some(rotation),
    };
    assert_eq!(
        carol
            .api
            .status(
                Method::DELETE,
                &format!("/vaults/{v}/members/{}", carol.id),
                Some(&leave)
            )
            .await,
        400
    );
}

#[tokio::test]
async fn a_signed_removal_carries_the_new_keys_entry() {
    use notekpr_core::memberlog::{LogBody, LogEntry, LogMember, LogState, key_commitment};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let v = alice.create_signed_vault("Signed").await;
    let e = alice
        .sign_next(
            &v,
            LogBody::Add {
                member: LogMember::new(&bob.id, Role::Editor, &bob.account.public()),
            },
        )
        .await;
    let (invitation, _) = alice
        .invited_and_accepted(&v, None, &bob.id, Role::Editor)
        .await
        .unwrap();
    let add = AddMemberRequest {
        user_id: bob.id.clone(),
        role: Role::Editor,
        key_envelope: None,
        log_entry: Some(e),
        invitation_id: Some(invitation),
    };
    assert_eq!(
        alice
            .api
            .status(Method::POST, &format!("/vaults/{v}/members"), Some(&add))
            .await,
        201
    );

    // `Remove`, then `Rotate` signed right after it.
    let (mut rotation, ring) = alice.rotation(&v, Some(&bob.id), &[], true).await;
    let remove = alice
        .sign_next(
            &v,
            LogBody::Remove {
                user_id: bob.id.clone(),
            },
        )
        .await;
    let rotate = LogEntry::sign(
        &alice.account,
        &alice.id,
        &v,
        Some(&remove),
        LogBody::Rotate {
            epoch: 2,
            key_commit: key_commitment(&v, 2, ring.get(2).unwrap()),
        },
        1,
    );
    let bob_member = format!("/vaults/{v}/members/{}", bob.id);
    let req = |rotation: &RotateKeysRequest| RemoveMemberRequest {
        log_entry: Some(remove.clone()),
        rotation: Some(rotation.clone()),
    };
    // Without the new key's entry, nothing changes.
    assert_eq!(
        alice
            .api
            .status(Method::DELETE, &bob_member, Some(&req(&rotation)))
            .await,
        409
    );
    assert_eq!(alice.member_log(&v).await.len(), 2);
    rotation.log_entry = Some(rotate);
    assert_eq!(
        alice
            .api
            .status(Method::DELETE, &bob_member, Some(&req(&rotation)))
            .await,
        204
    );
    let s = LogState::verify(&v, &alice.account.public(), &alice.member_log(&v).await).unwrap();
    assert!(s.member(&bob.id).is_none());
    assert_eq!(s.epoch, 2);
    assert_eq!(s.check_key(2, ring.get(2).unwrap()), Ok(true));
}

#[tokio::test]
async fn keys_someone_who_left_still_knows_are_marked_for_rotation() {
    use notekpr_core::engine;
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let bob = new_user(&srv.base, "bob").await;
    let carol = new_user(&srv.base, "carol").await;
    let dana = new_user(&srv.base, "dana").await;
    let erin = new_user(&srv.base, "erin").await;
    let frank = new_user(&srv.base, "frank").await;
    let v = alice.create_vault("Family").await;
    alice.share(&v, &bob.id, Role::Editor).await.unwrap();
    alice.share(&v, &carol.id, Role::Viewer).await.unwrap();
    let member = |u: &User| format!("/vaults/{v}/members/{}", u.id);

    // Someone who never got the key leaves: nothing to rotate.
    let (invitation, _) = alice
        .invited_and_accepted(&v, None, &dana.id, Role::Viewer)
        .await
        .unwrap();
    let add = AddMemberRequest {
        user_id: dana.id.clone(),
        role: Role::Viewer,
        key_envelope: None,
        log_entry: None,
        invitation_id: Some(invitation),
    };
    assert_eq!(
        alice
            .api
            .status(Method::POST, &format!("/vaults/{v}/members"), Some(&add))
            .await,
        201
    );
    assert_eq!(
        dana.api
            .status::<()>(Method::DELETE, &member(&dana), None)
            .await,
        204
    );
    assert!(!vault_info(&alice, &v).await.rotation_pending);

    // Bob leaves with it: the owner (only) is told, and rotating clears it.
    assert_eq!(
        bob.api
            .status::<()>(Method::DELETE, &member(&bob), None)
            .await,
        204
    );
    assert!(vault_info(&alice, &v).await.rotation_pending);
    assert!(!vault_info(&carol, &v).await.rotation_pending);
    alice.rotate(&v).await;
    assert!(!vault_info(&alice, &v).await.rotation_pending);

    // Erin removes a note shared with her from her list: its key is marked.
    let ring = share_note(&alice, &v, "n1", &erin).await;
    let erin_share = format!("/vaults/{v}/objects/n1/shares/{}", erin.id);
    // Only the owner makes a note's new key.
    let (_, rot) = engine::rotate_object_key(
        alice.ring(&v),
        &ring,
        "n1",
        &engine::ObjectMeta::titled("Shared"),
        &[],
        &notekpr_core::engine::KemKeys::none(),
    )
    .unwrap();
    let with_key = RemoveShareRequest {
        log_entry: None,
        rotation: Some(rot.clone()),
    };
    assert_eq!(
        erin.api
            .status(Method::DELETE, &erin_share, Some(&with_key))
            .await,
        400
    );
    assert_eq!(
        erin.api
            .status::<()>(Method::DELETE, &erin_share, None)
            .await,
        204
    );
    assert_eq!(vault_info(&alice, &v).await.notes_rotation_pending, ["n1"]);
    assert!(
        vault_info(&carol, &v)
            .await
            .notes_rotation_pending
            .is_empty()
    );
    let _: () = alice
        .api
        .put(&format!("/vaults/{v}/objects/n1/key"), &rot)
        .await;
    assert!(
        vault_info(&alice, &v)
            .await
            .notes_rotation_pending
            .is_empty()
    );

    // A note shared with frank is deleted for good: its key is rotated once
    // it is brought back (the owner hears of it), or with the vault's.
    share_note(&alice, &v, "n2", &frank).await;
    let mut wa = Ws::connect(&srv.ws, alice.api.token.as_ref().unwrap()).await;
    wa.send(&ClientMessage::Subscribe {
        vault_id: v.clone(),
        since: None,
        object_id: None,
    })
    .await;
    wa.until(|m| matches!(m, ServerMessage::Synced { .. }).then_some(()))
        .await;
    let n2 = format!("/vaults/{v}/objects/n2");
    assert_eq!(alice.api.status::<()>(Method::DELETE, &n2, None).await, 204);
    assert!(
        vault_info(&alice, &v)
            .await
            .notes_rotation_pending
            .is_empty()
    );
    let st = alice
        .api
        .status::<()>(Method::POST, &format!("{n2}/restore"), None)
        .await;
    assert!((200..300).contains(&st), "{st}");
    wa.until(|m| {
        matches!(
            m,
            ServerMessage::ObjectEvent {
                object_id,
                event: ObjectEventKind::SharesChanged,
                ..
            } if object_id == "n2"
        )
        .then_some(())
    })
    .await;
    assert_eq!(vault_info(&alice, &v).await.notes_rotation_pending, ["n2"]);
    alice.rotate(&v).await;
    assert!(
        vault_info(&alice, &v)
            .await
            .notes_rotation_pending
            .is_empty()
    );
}

/// Membership log entries of a kind a newer release added: nobody appends
/// one through this server, and what a newer one stored (before going back
/// to this release) is served as written — apps that know it verify it,
/// older ones say to update.
#[tokio::test]
async fn log_entries_of_kinds_from_newer_releases_pass_through_as_written() {
    use notekpr_core::memberlog::{LogBody, LogEntry, LogError, LogState};
    let srv = start().await;
    let mut alice = new_user(&srv.base, "alice").await;
    let v = alice.create_signed_vault("Team").await;
    let log = alice.member_log(&v).await;
    let head = log.last().unwrap();
    let mut newer = serde_json::to_value(LogEntry::sign(
        &alice.account,
        &alice.id,
        &v,
        Some(head),
        LogBody::RequireSigned { from_seq: 0 },
        2,
    ))
    .unwrap();
    newer["body"] = serde_json::json!({ "kind": "transfer", "to": "bob" });
    assert_eq!(
        alice
            .api
            .status(
                Method::POST,
                &format!("/vaults/{v}/log"),
                Some(&serde_json::json!({ "entry": newer }))
            )
            .await,
        400
    );
    sqlx::query(
        "INSERT INTO member_log (vault_id, seq, entry, hash, created_at) VALUES (?, ?, ?, ?, 0)",
    )
    .bind(&v)
    .bind((head.seq + 1) as i64)
    .bind(newer.to_string())
    .bind(vec![0u8; 32])
    .execute(&srv.state.db)
    .await
    .unwrap();
    let raw: serde_json::Value = alice.api.get(&format!("/vaults/{v}/log")).await;
    assert_eq!(raw["entries"][1], newer);
    let entries = alice.member_log(&v).await;
    assert_eq!(
        LogState::verify(&v, &alice.account.public(), &entries).err(),
        Some(LogError::Newer(head.seq + 1))
    );
}
