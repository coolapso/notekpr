use super::*;

struct Person {
    id: String,
    secret: AccountSecret,
}

fn person(id: &str) -> Person {
    Person {
        id: id.into(),
        secret: AccountSecret::generate(),
    }
}

fn member(p: &Person, role: Role) -> LogMember {
    LogMember::new(&p.id, role, &p.secret.public())
}

const V: &str = "vault1";

fn created(owner: &Person) -> (Vec<LogEntry>, VaultKey) {
    let k1 = VaultKey::generate();
    let e = LogEntry::sign(
        &owner.secret,
        &owner.id,
        V,
        None,
        LogBody::Create {
            owner: member(owner, Role::Owner),
            key_commit: key_commitment(V, 1, &k1),
        },
        1,
    );
    (vec![e], k1)
}

fn append(log: &mut Vec<LogEntry>, by: &Person, body: LogBody) {
    let e = LogEntry::sign(&by.secret, &by.id, V, log.last(), body, 2);
    log.push(e);
}

#[test]
fn a_log_tracks_members_roles_and_keys() {
    let (alice, bob, carol) = (person("alice"), person("bob"), person("carol"));
    let (mut log, k1) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&bob, Role::Editor),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&carol, Role::Viewer),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Role {
            user_id: "carol".into(),
            role: Role::Editor,
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Remove {
            user_id: "bob".into(),
        },
    );
    let k2 = VaultKey::generate();
    append(
        &mut log,
        &alice,
        LogBody::Rotate {
            epoch: 2,
            key_commit: key_commitment(V, 2, &k2),
        },
    );
    append(
        &mut log,
        &carol,
        LogBody::Leave {
            user_id: "carol".into(),
        },
    );
    let s = LogState::verify(V, &alice.secret.public(), &log).unwrap();
    assert_eq!(s.members.keys().collect::<Vec<_>>(), vec!["alice"]);
    assert_eq!(s.epoch, 2);
    assert_eq!(s.check_key(1, &k1), Ok(true));
    assert_eq!(s.check_key(2, &k2), Ok(true));
    assert_eq!(s.check_key(2, &k1), Err(KeyCheckError::Mismatch(2)));
    assert_eq!(s.check_key(3, &k2), Err(KeyCheckError::Unannounced(3)));
    // Epochs start at 1: a key "from before" the first one is the server's.
    assert_eq!(s.check_key(0, &k1), Err(KeyCheckError::Unannounced(0)));
    assert_eq!(s.head_seq, 6);
}

#[test]
fn roles_from_newer_releases_verify_as_written_and_may_only_read() {
    let (alice, carol, dave, rita) = (
        person("alice"),
        person("carol"),
        person("dave"),
        person("rita"),
    );
    let other = |name: &str| Role::Other(name.into());
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&dave, other("commenter")),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&carol, Role::Editor),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Role {
            user_id: "carol".into(),
            role: other("auditor"),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Share {
            object_id: "n9".into(),
            member: member(&rita, other("commenter")),
        },
    );
    append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
    // As an app of this release reads what a newer one wrote.
    let json = serde_json::to_string(&log).unwrap();
    let read: Vec<LogEntry> = serde_json::from_str(&json).unwrap();
    let s = LogState::verify(V, &alice.secret.public(), &read).unwrap();
    assert_eq!(s.member("dave").unwrap().role, other("commenter"));
    assert_eq!(s.member("carol").unwrap().role, other("auditor"));

    // They may comment, but nothing they write is theirs to write.
    let a = s.authors();
    let sig = sign_update(&dave.secret, V, "n1", b"ciphertext");
    assert_eq!(
        a.check_update("n1", 9, "dave", b"ciphertext", Some(&sig)),
        Err(AuthorError::NotAWriter("dave".into()))
    );
    assert!(!a.comment_keys("n1", "dave").is_empty());
    let sig = sign_update(&rita.secret, V, "n9", b"ciphertext");
    assert!(
        a.check_update("n9", 9, "rita", b"ciphertext", Some(&sig))
            .is_err()
    );
    assert!(!a.comment_keys("n9", "rita").is_empty());

    // The name is signed: a server can't turn it into a known role.
    let forged: Vec<LogEntry> =
        serde_json::from_str(&json.replace("\"commenter\"", "\"editor\"")).unwrap();
    assert!(LogState::verify(V, &alice.secret.public(), &forged).is_err());
}

#[test]
fn entries_of_kinds_from_newer_releases_stop_the_check_plainly() {
    let (alice, bob) = (person("alice"), person("bob"));
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&bob, Role::Editor),
        },
    );
    // As a newer release writes one, signed.
    let mut json = serde_json::to_value(&log).unwrap();
    json[1]["body"] = serde_json::json!({ "kind": "transfer", "to": "bob" });
    let read: Vec<LogEntry> = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(read[1].body, LogBody::Unknown);
    assert_eq!(
        LogState::verify(V, &alice.secret.public(), &read).err(),
        Some(LogError::Newer(1))
    );
    // Also as the first entry.
    json[0]["body"] = serde_json::json!({ "kind": "genesis" });
    let read: Vec<LogEntry> = serde_json::from_value(json).unwrap();
    assert_eq!(
        LogState::verify(V, &alice.secret.public(), &read).err(),
        Some(LogError::Newer(0))
    );
}

#[test]
fn admins_are_signed_members_who_write_but_never_get_single_notes() {
    let (alice, bob, carol, dave) = (
        person("alice"),
        person("bob"),
        person("carol"),
        person("dave"),
    );
    let anchor = alice.secret.public();
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&bob, Role::Admin),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&carol, Role::Viewer),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Role {
            user_id: "carol".into(),
            role: Role::Admin,
        },
    );
    append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert!(s.vouches_for("bob", Role::Admin, &bob.secret.public()));
    assert!(!s.vouches_for("bob", Role::Editor, &bob.secret.public()));
    assert_eq!(s.member("carol").unwrap().role, Role::Admin);

    // Admins write: what they sign is theirs.
    let sig = sign_update(&carol.secret, V, "n1", b"ciphertext");
    assert_eq!(
        s.authors()
            .check_update("n1", 5, "carol", b"ciphertext", Some(&sig)),
        Ok(())
    );

    // The role is signed: a server can't make an editor of an admin, or
    // the other way round.
    let mut forged = log.clone();
    if let LogBody::Add { member } = &mut forged[1].body {
        member.role = Role::Editor;
    }
    assert_eq!(
        LogState::verify(V, &anchor, &forged),
        Err(LogError::BadSignature(1))
    );

    // A single note is shared as editor or viewer, never as admin.
    append(
        &mut log,
        &alice,
        LogBody::Share {
            object_id: "n1".into(),
            member: member(&dave, Role::Admin),
        },
    );
    assert_eq!(
        LogState::verify(V, &anchor, &log),
        Err(LogError::Invalid(5, "notes are shared as editor or viewer"))
    );
}

#[test]
fn the_server_cannot_add_anyone_or_change_history() {
    let (alice, bob, mallory) = (person("alice"), person("bob"), person("mallory"));
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&bob, Role::Editor),
        },
    );
    let anchor = alice.secret.public();

    // An entry signed by anyone but the owner.
    let mut forged = log.clone();
    append(
        &mut forged,
        &mallory,
        LogBody::Add {
            member: member(&mallory, Role::Editor),
        },
    );
    assert_eq!(
        LogState::verify(V, &anchor, &forged),
        Err(LogError::Signer(2))
    );
    let mut forged = log.clone();
    let e = LogEntry::sign(
        &mallory.secret,
        "alice",
        V,
        log.last(),
        LogBody::Add {
            member: member(&mallory, Role::Editor),
        },
        3,
    );
    forged.push(e);
    assert_eq!(
        LogState::verify(V, &anchor, &forged),
        Err(LogError::BadSignature(2))
    );

    // A changed entry, a dropped entry, a swapped key, another vault.
    let mut changed = log.clone();
    if let LogBody::Add { member } = &mut changed[1].body {
        member.role = Role::Viewer;
    }
    assert_eq!(
        LogState::verify(V, &anchor, &changed),
        Err(LogError::BadSignature(1))
    );
    let mut dropped = log.clone();
    append(
        &mut dropped,
        &alice,
        LogBody::Remove {
            user_id: "bob".into(),
        },
    );
    dropped.remove(1);
    assert!(LogState::verify(V, &anchor, &dropped).is_err());
    let mut swapped = log.clone();
    if let LogBody::Add { member } = &mut swapped[1].body {
        member.enc_public = mallory.secret.public().enc_public.to_vec();
    }
    assert!(LogState::verify(V, &anchor, &swapped).is_err());
    assert!(LogState::verify("other", &anchor, &log).is_err());
    // A log made by someone else for the owner's vault.
    let (fake, _) = created(&mallory);
    assert!(LogState::verify(V, &anchor, &fake).is_err());

    // A fork: the client verified one history, the server continues
    // another (both signed by the owner at some point).
    let mut ours = LogState::verify(V, &anchor, &log).unwrap();
    let mut theirs = log[..1].to_vec();
    append(
        &mut theirs,
        &alice,
        LogBody::Add {
            member: member(&mallory, Role::Editor),
        },
    );
    append(
        &mut theirs,
        &alice,
        LogBody::Remove {
            user_id: "mallory".into(),
        },
    );
    assert_eq!(ours.extend(&theirs[2..]), Err(LogError::Fork(2)));
    assert_eq!(ours.extend(&theirs[1..]), Err(LogError::Sequence(1)));
}

#[test]
fn rules_are_enforced() {
    let (alice, bob) = (person("alice"), person("bob"));
    let anchor = alice.secret.public();
    let check = |body: LogBody, signer: &Person| {
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Editor),
            },
        );
        append(&mut log, signer, body);
        LogState::verify(V, &anchor, &log)
    };
    assert!(
        check(
            LogBody::Add {
                member: member(&bob, Role::Viewer)
            },
            &alice
        )
        .is_err(),
        "twice"
    );
    assert!(
        check(
            LogBody::Remove {
                user_id: "alice".into()
            },
            &alice
        )
        .is_err(),
        "owner"
    );
    assert!(
        check(
            LogBody::Role {
                user_id: "bob".into(),
                role: Role::Owner
            },
            &alice
        )
        .is_err()
    );
    assert!(
        check(
            LogBody::Leave {
                user_id: "bob".into()
            },
            &alice
        )
        .is_err(),
        "leave is self-signed"
    );
    assert!(
        check(
            LogBody::Leave {
                user_id: "bob".into()
            },
            &bob
        )
        .is_ok()
    );
    assert!(
        check(
            LogBody::Remove {
                user_id: "bob".into()
            },
            &bob
        )
        .is_err(),
        "only the owner removes"
    );
    let c = key_commitment(V, 3, &VaultKey::generate());
    assert!(
        check(
            LogBody::Rotate {
                epoch: 3,
                key_commit: c
            },
            &alice
        )
        .is_err(),
        "skipped an epoch"
    );
    let new_bob = person("bob");
    assert!(
        check(
            LogBody::Rekey {
                member: member(&new_bob, Role::Editor)
            },
            &alice
        )
        .is_ok()
    );
    assert!(
        check(
            LogBody::Rekey {
                member: member(&new_bob, Role::Viewer)
            },
            &alice
        )
        .is_err()
    );
}

#[test]
fn owners_are_equal_and_a_vault_keeps_one() {
    let (alice, bob, carol, dave) = (
        person("alice"),
        person("bob"),
        person("carol"),
        person("dave"),
    );
    let anchor = alice.secret.public();
    let (mut log, _) = created(&alice);
    for p in [&bob, &carol] {
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(p, Role::Editor),
            },
        );
    }
    let check = |log: &[LogEntry], by: &Person, body: LogBody| {
        let mut log = log.to_vec();
        append(&mut log, by, body);
        LogState::verify(V, &anchor, &log)
    };
    let owner = |id: &str| LogBody::MakeOwner { user_id: id.into() };
    // Only an owner makes owners, of members with keys; owners aren't
    // added or given the role any other way.
    assert_eq!(check(&log, &bob, owner("bob")), Err(LogError::Signer(3)));
    assert!(check(&log, &alice, owner("dave")).is_err(), "not a member");
    assert!(check(&log, &alice, owner("alice")).is_err(), "already one");
    assert!(
        check(
            &log,
            &alice,
            LogBody::Add {
                member: member(&dave, Role::Owner)
            }
        )
        .is_err()
    );
    let mut pending = log.clone();
    append(
        &mut pending,
        &alice,
        LogBody::Add {
            member: LogMember::pending("dave", Role::Editor),
        },
    );
    assert!(check(&pending, &alice, owner("dave")).is_err(), "no keys");
    append(&mut log, &alice, owner("bob"));
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert!(s.is_owner("bob") && s.is_owner("alice") && !s.is_owner("carol"));
    assert_eq!(s.owners().count(), 2);

    // Bob signs as an owner, and may remove the one who made him owner:
    // owners are equal. The log still verifies from its creator.
    append(&mut log, &bob, owner("carol"));
    append(
        &mut log,
        &bob,
        LogBody::Role {
            user_id: "alice".into(),
            role: Role::Editor,
        },
    );
    append(
        &mut log,
        &carol,
        LogBody::Remove {
            user_id: "alice".into(),
        },
    );
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert_eq!(
        s.owners().map(|m| m.user_id.as_str()).collect::<Vec<_>>(),
        vec!["bob", "carol"]
    );
    assert_eq!(creator(&log), Some(("alice".to_string(), anchor.clone())));
    // Alice, gone, signs nothing any more.
    assert_eq!(
        check(&log, &alice, owner("alice")),
        Err(LogError::Signer(7))
    );

    // An owner leaves or is demoted only while another stays.
    let mut last = log.clone();
    append(
        &mut last,
        &bob,
        LogBody::Leave {
            user_id: "bob".into(),
        },
    );
    LogState::verify(V, &anchor, &last).unwrap();
    for (by, body) in [
        (
            &carol,
            LogBody::Leave {
                user_id: "carol".into(),
            },
        ),
        (
            &carol,
            LogBody::Remove {
                user_id: "carol".into(),
            },
        ),
        (
            &carol,
            LogBody::Role {
                user_id: "carol".into(),
                role: Role::Viewer,
            },
        ),
    ] {
        assert!(check(&last, by, body).is_err(), "the last owner stays");
    }

    // An owner's new key is pinned by another owner, never by the owner.
    let new_bob = person("bob");
    let rekey = LogBody::Rekey {
        member: member(&new_bob, Role::Owner),
    };
    assert!(check(&log, &bob, rekey.clone()).is_err());
    let mut rekeyed = log.clone();
    append(&mut rekeyed, &carol, rekey);
    let s = LogState::verify(V, &anchor, &rekeyed).unwrap();
    assert!(s.vouches_for("bob", Role::Owner, &new_bob.secret.public()));
    // And the old key signs nothing then.
    assert_eq!(
        check(&rekeyed, &bob, owner("alice")),
        Err(LogError::BadSignature(8))
    );
}

#[test]
fn the_creator_is_named_with_the_key_the_log_pins() {
    let alice = person("alice");
    assert_eq!(creator(&[]), None);
    let (log, _) = created(&alice);
    assert_eq!(
        creator(&log),
        Some(("alice".to_string(), alice.secret.public()))
    );
    let checkpoint = LogEntry::sign(
        &alice.secret,
        "alice",
        V,
        None,
        LogBody::Checkpoint {
            members: vec![member(&alice, Role::Owner)],
            epoch: 1,
            key_commit: key_commitment(V, 1, &VaultKey::generate()),
        },
        1,
    );
    assert_eq!(
        creator(&[checkpoint]),
        Some(("alice".to_string(), alice.secret.public()))
    );
}

#[test]
fn people_without_keys_yet_get_them_pinned_later() {
    let (alice, bob) = (person("alice"), person("bob"));
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: LogMember::pending("bob", Role::Editor),
        },
    );
    let s = LogState::verify(V, &alice.secret.public(), &log).unwrap();
    assert!(!s.vouches_for("bob", Role::Editor, &bob.secret.public()));
    append(
        &mut log,
        &alice,
        LogBody::Rekey {
            member: member(&bob, Role::Editor),
        },
    );
    let s = LogState::verify(V, &alice.secret.public(), &log).unwrap();
    assert!(s.vouches_for("bob", Role::Editor, &bob.secret.public()));
    // Leaving needs keys to sign with: a pending member can't sign.
    let (mut log2, _) = created(&alice);
    append(
        &mut log2,
        &alice,
        LogBody::Add {
            member: LogMember::pending("bob", Role::Editor),
        },
    );
    append(
        &mut log2,
        &bob,
        LogBody::Leave {
            user_id: "bob".into(),
        },
    );
    assert!(LogState::verify(V, &alice.secret.public(), &log2).is_err());
}

#[test]
fn a_checkpoint_starts_the_log_of_an_existing_vault() {
    let (alice, bob) = (person("alice"), person("bob"));
    let k3 = VaultKey::generate();
    let e = LogEntry::sign(
        &alice.secret,
        "alice",
        V,
        None,
        LogBody::Checkpoint {
            members: vec![member(&alice, Role::Owner), member(&bob, Role::Viewer)],
            epoch: 3,
            key_commit: key_commitment(V, 3, &k3),
        },
        1,
    );
    let s = LogState::verify(V, &alice.secret.public(), &[e]).unwrap();
    assert!(s.vouches_for("bob", Role::Viewer, &bob.secret.public()));
    assert!(!s.vouches_for("bob", Role::Editor, &bob.secret.public()));
    assert_eq!(s.check_key(3, &k3), Ok(true));
    assert_eq!(
        s.check_key(2, &k3),
        Ok(false),
        "older epochs have no commitment"
    );
}

/// People a note is shared with don't see the log: an owner proof shows
/// them that whoever signed the note's key is an owner, from the log's
/// first entry, entry by entry. Nothing the server leaves out or makes
/// up passes, once they know where the vault's history starts.
#[test]
fn an_owner_proof_shows_who_owns_the_vault() {
    let (alice, bob, carol, dave, eve) = (
        person("alice"),
        person("bob"),
        person("carol"),
        person("dave"),
        person("eve"),
    );
    let (mut log, _) = created(&alice);
    let add = |log: &mut Vec<LogEntry>, by: &Person, who: &Person| {
        append(
            log,
            by,
            LogBody::Add {
                member: member(who, Role::Editor),
            },
        )
    };
    let make_owner = |log: &mut Vec<LogEntry>, by: &Person, who: &Person| {
        append(
            log,
            by,
            LogBody::MakeOwner {
                user_id: who.id.clone(),
            },
        )
    };
    add(&mut log, &alice, &bob);
    add(&mut log, &alice, &dave);
    make_owner(&mut log, &alice, &bob);
    append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
    add(&mut log, &bob, &carol);
    make_owner(&mut log, &bob, &carol);
    LogState::verify(V, &alice.secret.public(), &log).unwrap();

    // Carol, made an owner by Bob, made one by Alice: just those entries.
    let proof = owner_proof(&log, "carol");
    let seqs: Vec<u64> = proof.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![0, 1, 3, 5, 6]);
    let ok = check_owner_proof(V, Some("alice"), &proof, "carol").unwrap();
    assert_eq!(ok.key, carol.secret.public());
    assert_eq!(
        (ok.root.as_str(), &ok.root_key),
        ("alice", &alice.secret.public())
    );
    // The first time, whoever started the log is taken as its root.
    assert_eq!(check_owner_proof(V, None, &proof, "carol").unwrap(), ok);
    // The root needs none.
    assert_eq!(owner_proof(&log, "alice").len(), 1);
    // Not an owner: no proof, which never counts, not even for the
    // root; one meant for someone else shows nothing.
    assert!(owner_proof(&log, "dave").is_empty());
    for root in [None, Some("alice")] {
        assert_eq!(
            check_owner_proof(V, root, &[], "alice"),
            Err(OwnerProofError::Missing)
        );
    }
    assert_eq!(
        check_owner_proof(V, Some("alice"), &proof, "dave"),
        Err(OwnerProofError::NotOwner("dave".into()))
    );

    // An entry left out: Carol isn't shown an owner.
    let gap: Vec<LogEntry> = proof.iter().filter(|e| e.seq != 6).cloned().collect();
    assert_eq!(
        check_owner_proof(V, Some("alice"), &gap, "carol"),
        Err(OwnerProofError::NotOwner("carol".into()))
    );
    // Or the one that made Bob an owner: his entries don't count.
    let gap: Vec<LogEntry> = proof.iter().filter(|e| e.seq != 3).cloned().collect();
    assert_eq!(
        check_owner_proof(V, Some("alice"), &gap, "carol"),
        Err(OwnerProofError::Log(LogError::Signer(5)))
    );
    // A changed entry: Eve's key in place of Carol's.
    let mut forged = proof.clone();
    forged[3].body = LogBody::Add {
        member: LogMember::new("carol", Role::Editor, &eve.secret.public()),
    };
    assert_eq!(
        check_owner_proof(V, Some("alice"), &forged, "carol"),
        Err(OwnerProofError::Log(LogError::BadSignature(5)))
    );
    // Out of order.
    let mut shuffled = proof.clone();
    shuffled.swap(3, 4);
    assert!(check_owner_proof(V, Some("alice"), &shuffled, "carol").is_err());

    // A history the server made up, starting with an account of its own.
    let (mut fake, _) = created(&eve);
    add(&mut fake, &eve, &carol);
    make_owner(&mut fake, &eve, &carol);
    let made_up = owner_proof(&fake, "carol");
    assert_eq!(
        check_owner_proof(V, Some("alice"), &made_up, "carol"),
        Err(OwnerProofError::Root)
    );

    // A new key, pinned by another owner: the proof has it.
    let carol2 = Person {
        id: "carol".into(),
        secret: AccountSecret::generate(),
    };
    append(
        &mut log,
        &bob,
        LogBody::Rekey {
            member: member(&carol2, Role::Owner),
        },
    );
    let ok = check_owner_proof(V, Some("alice"), &owner_proof(&log, "carol"), "carol").unwrap();
    assert_eq!(ok.key, carol2.secret.public());
    // Demoted: no longer shown an owner.
    append(
        &mut log,
        &alice,
        LogBody::Role {
            user_id: "carol".into(),
            role: Role::Editor,
        },
    );
    assert!(owner_proof(&log, "carol").is_empty());
}

/// A vault signed from its start (cut-off 0): no position the server
/// gives content makes it exempt, so a viewer's unsigned writing
/// passed off as old, at 0 or anywhere, is refused. With a later
/// cut-off, what is below it stays exempt (vaults from before
/// signatures).
#[test]
fn a_vault_signed_from_its_start_exempts_nothing() {
    let (alice, vic) = (person("alice"), person("vic"));
    let anchor = alice.secret.public();
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&vic, Role::Viewer),
        },
    );
    let mut from_start = log.clone();
    append(
        &mut from_start,
        &alice,
        LogBody::RequireSigned { from_seq: 0 },
    );
    let a = LogState::verify(V, &anchor, &from_start).unwrap().authors();
    for seq in [0, 1, 5] {
        assert_eq!(
            a.check_update("n1", seq, "alice", b"by vic", None),
            Err(AuthorError::Unsigned),
            "position {seq}"
        );
        assert_eq!(
            a.check_snapshot("n1", seq, "alice", b"by vic", None),
            Err(AuthorError::Unsigned),
            "covering {seq}"
        );
    }
    let sig = sign_update(&alice.secret, V, "n1", b"real");
    assert_eq!(
        a.check_update("n1", 1, "alice", b"real", Some(&sig)),
        Ok(())
    );

    append(&mut log, &alice, LogBody::RequireSigned { from_seq: 5 });
    let later = LogState::verify(V, &anchor, &log).unwrap().authors();
    assert_eq!(later.check_update("n1", 5, "alice", b"old", None), Ok(()));
    assert_eq!(
        later.check_update("n1", 6, "alice", b"new", None),
        Err(AuthorError::Unsigned)
    );
}

#[test]
fn content_must_come_from_someone_who_could_write_it() {
    let (alice, bob, vic, rita, eve) = (
        person("alice"),
        person("bob"),
        person("vic"),
        person("rita"),
        person("eve"),
    );
    let anchor = alice.secret.public();
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&bob, Role::Editor),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&vic, Role::Viewer),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::Share {
            object_id: "n1".into(),
            member: member(&rita, Role::Editor),
        },
    );
    let before = LogState::verify(V, &anchor, &log).unwrap().authors();
    append(&mut log, &alice, LogBody::RequireSigned { from_seq: 10 });
    // Bob is demoted later: what he wrote as an editor stays valid.
    append(
        &mut log,
        &alice,
        LogBody::Role {
            user_id: "bob".into(),
            role: Role::Viewer,
        },
    );
    let a = LogState::verify(V, &anchor, &log).unwrap().authors();
    let upd = |p: &Person, oid: &str| {
        (
            b"ciphertext".to_vec(),
            sign_update(&p.secret, V, oid, b"ciphertext"),
        )
    };

    let (pl, sig) = upd(&bob, "n1");
    assert_eq!(a.check_update("n1", 11, "bob", &pl, Some(&sig)), Ok(()));
    assert_eq!(
        a.check_update("n1", 11, "bob", &pl, None),
        Err(AuthorError::Unsigned)
    );
    assert_eq!(
        a.check_update("n1", 9, "bob", &pl, None),
        Ok(()),
        "from before the requirement"
    );
    // Signed by Eve, but the server says Bob wrote it.
    let (pl2, forged) = upd(&eve, "n1");
    assert_eq!(
        a.check_update("n1", 11, "bob", &pl2, Some(&forged)),
        Err(AuthorError::BadSignature("bob".into()))
    );
    // A different ciphertext under Bob's signature.
    assert!(
        a.check_update("n1", 11, "bob", b"other", Some(&sig))
            .is_err()
    );
    // Vic only ever viewed; Eve was never anywhere.
    let (pl3, vsig) = upd(&vic, "n1");
    assert_eq!(
        a.check_update("n1", 11, "vic", &pl3, Some(&vsig)),
        Err(AuthorError::NotAWriter("vic".into()))
    );
    assert!(
        a.check_update("n1", 11, "eve", &pl2, Some(&forged))
            .is_err()
    );
    // Rita may edit the one note shared with her, nothing else.
    let (pl4, rsig) = upd(&rita, "n1");
    assert_eq!(a.check_update("n1", 11, "rita", &pl4, Some(&rsig)), Ok(()));
    let (pl5, rsig2) = upd(&rita, "n2");
    assert!(
        a.check_update("n2", 11, "rita", &pl5, Some(&rsig2))
            .is_err()
    );
    // Snapshots: what they cover is signed too.
    let ssig = sign_snapshot(&bob.secret, V, "n1", 12, b"state");
    assert_eq!(
        a.check_snapshot("n1", 12, "bob", b"state", Some(&ssig)),
        Ok(())
    );
    assert!(
        a.check_snapshot("n1", 99, "bob", b"state", Some(&ssig))
            .is_err(),
        "relabelled"
    );
    assert_eq!(
        a.check_snapshot("n1", 12, "bob", b"state", None),
        Err(AuthorError::Unsigned)
    );
    // Before the requirement nothing unsigned is refused.
    assert_eq!(before.check_update("n1", 11, "bob", &pl, None), Ok(()));

    // Comments: anyone who can read the note, viewers too — on the note
    // they can read, under keys the log knows.
    let (cpl, csig) = upd(&vic, "c_n1");
    assert_eq!(a.check_update("c_n1", 11, "vic", &cpl, Some(&csig)), Ok(()));
    let (rpl, rcsig) = upd(&rita, "c_n1");
    assert_eq!(
        a.check_update("c_n1", 11, "rita", &rpl, Some(&rcsig)),
        Ok(())
    );
    let (rpl2, rcsig2) = upd(&rita, "c_n2");
    assert!(
        a.check_update("c_n2", 11, "rita", &rpl2, Some(&rcsig2))
            .is_err()
    );
    let (epl, esig) = upd(&eve, "c_n1");
    assert!(
        a.check_update("c_n1", 11, "eve", &epl, Some(&esig))
            .is_err()
    );
    assert_eq!(a.comment_keys("n1", "vic"), [&vic.secret.public()]);
    assert_eq!(a.comment_keys("n1", "rita"), [&rita.secret.public()]);
    assert!(a.comment_keys("n2", "rita").is_empty());
}

#[test]
fn share_rules() {
    let (alice, bob, rita) = (person("alice"), person("bob"), person("rita"));
    let anchor = alice.secret.public();
    let check = |bodies: Vec<LogBody>| {
        let (mut log, _) = created(&alice);
        append(
            &mut log,
            &alice,
            LogBody::Add {
                member: member(&bob, Role::Editor),
            },
        );
        for b in bodies {
            append(&mut log, &alice, b);
        }
        LogState::verify(V, &anchor, &log)
    };
    let share = |p: &Person, role| LogBody::Share {
        object_id: "n1".into(),
        member: member(p, role),
    };
    assert!(
        check(vec![share(&bob, Role::Viewer)]).is_err(),
        "members have the vault"
    );
    assert!(check(vec![share(&rita, Role::Owner)]).is_err());
    assert!(
        check(vec![LogBody::Share {
            object_id: "n1".into(),
            member: LogMember::pending("rita", Role::Viewer)
        }])
        .is_err(),
        "recipients need keys"
    );
    let un = LogBody::Unshare {
        object_id: "n1".into(),
        user_id: "rita".into(),
    };
    assert!(check(vec![un.clone()]).is_err(), "not shared");
    let s = check(vec![share(&rita, Role::Viewer), share(&rita, Role::Editor)]).unwrap();
    assert_eq!(
        s.shares[&("n1".to_string(), "rita".to_string())].role,
        Role::Editor
    );
    let s = check(vec![share(&rita, Role::Viewer), un]).unwrap();
    assert!(s.shares.is_empty());
    let req = LogBody::RequireSigned { from_seq: 0 };
    assert!(check(vec![req.clone(), req]).is_err(), "once");
    // Joining the vault ends their single-note shares.
    let s = check(vec![
        share(&rita, Role::Viewer),
        LogBody::Add {
            member: member(&rita, Role::Viewer),
        },
    ])
    .unwrap();
    assert!(s.shares.is_empty());
}

#[test]
fn note_grants_bind_the_key_the_person_and_the_note() {
    let (alice, mallory) = (person("alice"), person("mallory"));
    let k = VaultKey::generate();
    let sig = sign_note_grant(&alice.secret, V, "n1", "rita", 0x8000_0002, &k);
    let ok = |owner: &Person, o: &str, u: &str, e: u32, key: &VaultKey| {
        verify_note_grant(&owner.secret.public(), None, V, o, u, e, key, &sig, None)
    };
    assert!(ok(&alice, "n1", "rita", 0x8000_0002, &k));
    assert!(
        !ok(&alice, "n1", "rita", 0x8000_0002, &VaultKey::generate()),
        "another key"
    );
    assert!(!ok(&alice, "n2", "rita", 0x8000_0002, &k));
    assert!(!ok(&alice, "n1", "eve", 0x8000_0002, &k));
    assert!(!ok(&alice, "n1", "rita", 0x8000_0003, &k));
    assert!(
        !ok(&mallory, "n1", "rita", 0x8000_0002, &k),
        "not by the owner"
    );
}

/// A grant with both halves (#79): checked with the owner's ML-DSA key
/// where the proof gives it, then both are needed; where it doesn't,
/// Ed25519 alone, as before.
#[test]
fn note_grants_need_both_halves_where_the_owners_keys_are_known() {
    let (alice, mallory) = (person("alice"), person("mallory"));
    let k = VaultKey::generate();
    let e = 0x8000_0002;
    let both = sign_note_grant_hybrid(&alice.secret, V, "n1", "rita", e, &k);
    let ed = sign_note_grant(&alice.secret, V, "n1", "rita", e, &k);
    let ml_dsa = alice.secret.pq_public().ml_dsa_public;
    let ok = |ml: Option<&[u8]>, sig: &[u8], pq: Option<&[u8]>| {
        verify_note_grant(&alice.secret.public(), ml, V, "n1", "rita", e, &k, sig, pq)
    };
    assert!(ok(Some(&ml_dsa), &both.signature, Some(&both.pq_signature)));
    assert!(
        !ok(Some(&ml_dsa), &ed, None),
        "Ed25519 alone, the keys known"
    );
    assert!(ok(None, &ed, None), "the keys unknown: as before");
    assert!(ok(None, &both.signature, Some(&both.pq_signature)));
    let theirs = sign_note_grant_hybrid(&mallory.secret, V, "n1", "rita", e, &k);
    assert!(!ok(
        Some(&ml_dsa),
        &both.signature,
        Some(&theirs.pq_signature)
    ));
    let other = sign_note_grant_hybrid(&alice.secret, V, "n1", "eve", e, &k);
    assert!(!ok(
        Some(&ml_dsa),
        &both.signature,
        Some(&other.pq_signature)
    ));
}

#[test]
fn entries_survive_json() {
    let (alice, bob) = (person("alice"), person("bob"));
    let (mut log, _) = created(&alice);
    append(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&bob, Role::Editor),
        },
    );
    append(
        &mut log,
        &alice,
        LogBody::MakeOwner {
            user_id: "bob".into(),
        },
    );
    let j = serde_json::to_string(&log).unwrap();
    assert!(j.contains(r#""kind":"make_owner""#), "{j}");
    let back: Vec<LogEntry> = serde_json::from_str(&j).unwrap();
    assert_eq!(back, log);
    assert!(LogState::verify(V, &alice.secret.public(), &back).is_ok());
}

// ------------------------------------------------ post-quantum keys (#79)

/// A log written by release 1.2.0, before post-quantum keys: it must
/// read, verify and hash exactly as it did, and write back unchanged.
#[test]
fn a_log_from_before_post_quantum_keys_verifies_byte_for_byte() {
    let json = include_str!("../../tests/fixtures/member-log-1.2.0.json");
    let log: Vec<LogEntry> = serde_json::from_str(json).unwrap();
    let hex = |b: &[u8]| data_encoding::HEXLOWER.encode(b);
    let (creator_id, key) = creator(&log).unwrap();
    assert_eq!(creator_id, "alice");
    let s = LogState::verify("vault-fixture", &key, &log).unwrap();
    assert_eq!(
        hex(&s.head_hash),
        "5cc34e8ae13aed97f0b4f2606b625f1a7ae680f546fb0579dc285286d7dfc9af"
    );
    assert_eq!(
        hex(&log[0].hash()),
        "b44c6ea2efc1f2061c5043688d1aa070ac94c2a60e61f0b20e0cb6416dd252ca"
    );
    assert_eq!(serde_json::to_string_pretty(&log).unwrap() + "\n", json);
    assert!(log.iter().all(|e| e.pq_signature.is_none()));
    assert!(s.members.values().all(|m| m.pq.is_none()));
    // An owner proof from it still checks out.
    let proof = owner_proof(&log, "bob");
    assert!(check_owner_proof("vault-fixture", Some("alice"), &proof, "bob").is_ok());
    // And it goes on with post-quantum keys: Bob, its owner now
    // (`secret(0x50)` in the fixture's maker), writes down his own.
    let mut b = vec![1u8];
    b.extend_from_slice(&[0x50; 32]);
    b.extend_from_slice(&[0x51; 32]);
    b.extend_from_slice(&[0x52; 32]);
    let bob = AccountSecret::from_bytes(&b).unwrap();
    let mut s = s;
    let own = LogEntry::sign_hybrid(
        &bob,
        "bob",
        "vault-fixture",
        log.last(),
        LogBody::PqKeys {
            member: LogMember::new("bob", Role::Owner, &bob.public())
                .with_pq(Some(bob.pq_public())),
        },
        3,
    );
    s.apply(&own).unwrap();
    let next = LogEntry::sign(
        &bob,
        "bob",
        "vault-fixture",
        Some(&own),
        LogBody::RequireSigned { from_seq: 1 },
        4,
    );
    assert_eq!(s.clone().apply(&next), Err(LogError::BadSignature(14)));
}

fn with_pq(p: &Person, role: Role) -> LogMember {
    member(p, role).with_pq(Some(p.secret.pq_public()))
}

/// A vault made with post-quantum keys: `Create` carries the creator's,
/// signed with both halves.
fn created_pq(owner: &Person) -> Vec<LogEntry> {
    vec![LogEntry::sign_hybrid(
        &owner.secret,
        &owner.id,
        V,
        None,
        LogBody::Create {
            owner: with_pq(owner, Role::Owner),
            key_commit: key_commitment(V, 1, &VaultKey::generate()),
        },
        1,
    )]
}

fn append_pq(log: &mut Vec<LogEntry>, by: &Person, body: LogBody) {
    let e = LogEntry::sign_hybrid(&by.secret, &by.id, V, log.last(), body, 2);
    log.push(e);
}

/// A vault from before #79: a checkpoint, with Ed25519 alone.
fn checkpointed(owner: &Person, others: &[(&Person, Role)]) -> Vec<LogEntry> {
    let mut members = vec![member(owner, Role::Owner)];
    members.extend(others.iter().map(|(p, r)| member(p, r.clone())));
    vec![LogEntry::sign(
        &owner.secret,
        &owner.id,
        V,
        None,
        LogBody::Checkpoint {
            members,
            epoch: 1,
            key_commit: key_commitment(V, 1, &VaultKey::generate()),
        },
        1,
    )]
}

fn pq_keys(p: &Person, role: Role) -> LogBody {
    LogBody::PqKeys {
        member: with_pq(p, role),
    }
}

#[test]
fn hybrid_signatures_need_both_halves_where_the_key_is_known() {
    let a = AccountSecret::generate();
    let pq = a.pq_public();
    let sig = a.sign_hybrid(b"statement");
    let check = |ml_dsa: Option<&[u8]>, sig: &[u8], pq_sig: Option<&[u8]>| {
        keys::verify_hybrid(&a.public(), ml_dsa, b"statement", sig, pq_sig)
    };
    let ml_dsa = Some(pq.ml_dsa_public.as_slice());
    assert!(check(ml_dsa, &sig.signature, Some(&sig.pq_signature)).is_ok());
    // Known key: the second half is required, and must be theirs.
    assert!(check(ml_dsa, &sig.signature, None).is_err());
    let other = AccountSecret::generate().sign_hybrid(b"statement");
    assert!(check(ml_dsa, &sig.signature, Some(&other.pq_signature)).is_err());
    let mut bad = sig.pq_signature.clone();
    bad[7] ^= 1;
    assert!(check(ml_dsa, &sig.signature, Some(&bad)).is_err());
    // Each half on its own counts for nothing.
    assert!(check(ml_dsa, &other.signature, Some(&sig.pq_signature)).is_err());
    // Unknown key: Ed25519 alone, as before.
    assert!(check(None, &sig.signature, None).is_ok());
    assert!(check(None, &other.signature, None).is_err());
    // Over another statement, neither.
    assert!(
        keys::verify_hybrid(
            &a.public(),
            ml_dsa,
            b"statemenT",
            &sig.signature,
            Some(&sig.pq_signature)
        )
        .is_err()
    );
}

#[test]
fn a_vault_made_with_post_quantum_keys_signs_with_both_halves() {
    let (alice, bob, carol) = (person("alice"), person("bob"), person("carol"));
    let anchor = alice.secret.public();
    let mut log = created_pq(&alice);
    append_pq(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
    append_pq(
        &mut log,
        &alice,
        LogBody::Add {
            member: with_pq(&bob, Role::Editor),
        },
    );
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert_eq!(s.pq("alice"), Some(&alice.secret.pq_public()));
    assert_eq!(s.pq("bob"), Some(&bob.secret.pq_public()));
    let add_carol = LogBody::Add {
        member: with_pq(&carol, Role::Viewer),
    };
    assert!(s.signs_hybrid("alice", &add_carol));

    // Ed25519 alone, once the log has the signer's keys: refused.
    let mut ed_only = log.clone();
    append(&mut ed_only, &alice, add_carol.clone());
    assert_eq!(
        LogState::verify(V, &anchor, &ed_only).err(),
        Some(LogError::BadSignature(3))
    );
    // The second half by another key, or taken off: refused.
    let mut other = log.clone();
    append_pq(&mut other, &alice, add_carol.clone());
    let mut ok = other.clone();
    LogState::verify(V, &anchor, &ok).unwrap();
    let mallory = person("mallory");
    other[3].pq_signature = Some(crypto::ml_dsa_sign(
        &mallory.secret.ml_dsa_seed().0,
        &other[3].statement(V),
    ));
    assert_eq!(
        LogState::verify(V, &anchor, &other).err(),
        Some(LogError::BadSignature(3))
    );
    ok[3].pq_signature = None;
    assert!(LogState::verify(V, &anchor, &ok).is_err());
    // The first entry too: `Create` with keys, Ed25519 alone.
    let mut first = created_pq(&alice);
    first[0].pq_signature = None;
    assert!(LogState::verify(V, &anchor, &first).is_err());
    // Signed by another ML-DSA key than the one it gives (rule 2).
    let mut first = created_pq(&alice);
    first[0].pq_signature = Some(crypto::ml_dsa_sign(
        &mallory.secret.ml_dsa_seed().0,
        &first[0].statement(V),
    ));
    assert_eq!(
        LogState::verify(V, &anchor, &first).err(),
        Some(LogError::BadSignature(0))
    );
    // The second half is covered by the hash: changed, the next entry
    // no longer continues the log.
    let mut swapped = log.clone();
    let again = LogEntry::sign_hybrid(
        &alice.secret,
        "alice",
        V,
        Some(&log[0]),
        LogBody::RequireSigned { from_seq: 0 },
        2,
    );
    assert_ne!(again.pq_signature, swapped[1].pq_signature);
    swapped[1] = again;
    assert_eq!(
        LogState::verify(V, &anchor, &swapped).err(),
        Some(LogError::Fork(2))
    );
    // A member with keys leaves with both halves too.
    let mut left = log.clone();
    append(
        &mut left,
        &bob,
        LogBody::Leave {
            user_id: "bob".into(),
        },
    );
    assert!(LogState::verify(V, &anchor, &left).is_err());
    let mut left = log.clone();
    append_pq(
        &mut left,
        &bob,
        LogBody::Leave {
            user_id: "bob".into(),
        },
    );
    assert!(LogState::verify(V, &anchor, &left).is_ok());
    // And entries survive JSON, keys and second halves included.
    let back: Vec<LogEntry> = serde_json::from_str(&serde_json::to_string(&log).unwrap()).unwrap();
    assert_eq!(back, log);
}

/// Rule 5: a second half from someone without keys in the log is
/// refused, not ignored; so a vault from before starts as before.
#[test]
fn a_second_half_without_keys_in_the_log_is_refused() {
    let alice = person("alice");
    let anchor = alice.secret.public();
    // Plain `Create`, signed with both halves.
    let e = LogEntry::sign_hybrid(
        &alice.secret,
        "alice",
        V,
        None,
        LogBody::Create {
            owner: member(&alice, Role::Owner),
            key_commit: key_commitment(V, 1, &VaultKey::generate()),
        },
        1,
    );
    assert!(matches!(
        LogState::verify(V, &anchor, &[e]),
        Err(LogError::Invalid(0, _))
    ));
    let mut log = checkpointed(&alice, &[]);
    let mut hybrid = log.clone();
    append_pq(&mut hybrid, &alice, LogBody::RequireSigned { from_seq: 0 });
    assert!(matches!(
        LogState::verify(V, &anchor, &hybrid),
        Err(LogError::Invalid(1, _))
    ));
    append(&mut log, &alice, LogBody::RequireSigned { from_seq: 0 });
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert!(!s.signs_hybrid("alice", &LogBody::RequireSigned { from_seq: 1 }));
    // A checkpoint never carries keys, nor a second half.
    let with_keys = LogEntry::sign(
        &alice.secret,
        "alice",
        V,
        None,
        LogBody::Checkpoint {
            members: vec![with_pq(&alice, Role::Owner)],
            epoch: 1,
            key_commit: key_commitment(V, 1, &VaultKey::generate()),
        },
        1,
    );
    assert!(LogState::verify(V, &anchor, std::slice::from_ref(&with_keys)).is_err());
    let mut both = with_keys;
    if let LogBody::Checkpoint { members, .. } = &mut both.body {
        members[0].pq = None;
    }
    let both = LogEntry::sign_hybrid(&alice.secret, "alice", V, None, both.body, 1);
    assert!(LogState::verify(V, &anchor, &[both]).is_err());
}

/// A vault from before #79: its owner's app writes down their own keys
/// (rule 2), then everyone's; from each person's entry on, what they
/// sign needs both halves.
#[test]
fn pq_keys_bring_a_vault_from_before_over() {
    let (alice, bob, dave, rita) = (
        person("alice"),
        person("bob"),
        person("dave"),
        person("rita"),
    );
    let anchor = alice.secret.public();
    let mut log = checkpointed(&alice, &[(&bob, Role::Editor), (&dave, Role::Viewer)]);
    append(
        &mut log,
        &alice,
        LogBody::MakeOwner {
            user_id: "bob".into(),
        },
    );
    append(
        &mut log,
        &bob,
        LogBody::Share {
            object_id: "n1".into(),
            member: member(&rita, Role::Editor),
        },
    );
    append(
        &mut log,
        &bob,
        LogBody::Share {
            object_id: "n2".into(),
            member: member(&rita, Role::Viewer),
        },
    );
    LogState::verify(V, &anchor, &log).unwrap();

    // Her own keys, with Ed25519 alone or by another key: refused.
    let mut own = log.clone();
    append(&mut own, &alice, pq_keys(&alice, Role::Owner));
    assert!(LogState::verify(V, &anchor, &own).is_err());
    let mut own = log.clone();
    let mut body = pq_keys(&alice, Role::Owner);
    if let LogBody::PqKeys { member } = &mut body {
        member.pq = Some(person("mallory").secret.pq_public());
    }
    append_pq(&mut own, &alice, body);
    assert_eq!(
        LogState::verify(V, &anchor, &own).err(),
        Some(LogError::BadSignature(4))
    );
    // As it's done.
    append_pq(&mut log, &alice, pq_keys(&alice, Role::Owner));
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert_eq!(s.pq("alice"), Some(&alice.secret.pq_public()));
    assert!(s.signs_hybrid("alice", &LogBody::RequireSigned { from_seq: 0 }));
    // Bob has none yet: his entries are as before, until his.
    assert!(!s.signs_hybrid("bob", &LogBody::RequireSigned { from_seq: 0 }));
    let mut by_bob = log.clone();
    append(&mut by_bob, &bob, LogBody::RequireSigned { from_seq: 0 });
    assert!(LogState::verify(V, &anchor, &by_bob).is_ok());
    // Alice writes down Bob's, Dave's and Rita's (on both of her notes).
    append_pq(&mut log, &alice, pq_keys(&bob, Role::Owner));
    append_pq(&mut log, &alice, pq_keys(&dave, Role::Viewer));
    append_pq(&mut log, &alice, pq_keys(&rita, Role::Viewer));
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert_eq!(s.pq("bob"), Some(&bob.secret.pq_public()));
    assert_eq!(s.pq("dave"), Some(&dave.secret.pq_public()));
    for n in ["n1", "n2"] {
        let shared = &s.shares[&(n.to_string(), "rita".to_string())];
        assert_eq!(shared.pq, Some(rita.secret.pq_public()), "{n}");
    }
    // Now Bob's need both halves.
    let mut by_bob = log.clone();
    append(&mut by_bob, &bob, LogBody::RequireSigned { from_seq: 0 });
    assert!(LogState::verify(V, &anchor, &by_bob).is_err());
    let mut by_bob = log.clone();
    append_pq(&mut by_bob, &bob, LogBody::RequireSigned { from_seq: 0 });
    assert!(LogState::verify(V, &anchor, &by_bob).is_ok());

    let refused = |body: LogBody| {
        let mut l = log.clone();
        append_pq(&mut l, &alice, body);
        LogState::verify(V, &anchor, &l).is_err()
    };
    // A second time, the same keys or others.
    assert!(refused(pq_keys(&dave, Role::Viewer)), "a second pq_keys");
    let mut other = pq_keys(&dave, Role::Viewer);
    if let LogBody::PqKeys { member } = &mut other {
        member.pq = Some(person("x").secret.pq_public());
    }
    assert!(refused(other));
    // Not as the log has them: another account key, nobody it has, no
    // keys at all, keys without an account key, malformed keys.
    let carol = person("carol");
    let dave2 = Person {
        id: "dave".into(),
        secret: AccountSecret::generate(),
    };
    let mut fresh = checkpointed(&alice, &[(&dave, Role::Viewer)]);
    append(
        &mut fresh,
        &alice,
        LogBody::Share {
            object_id: "n1".into(),
            member: member(&rita, Role::Editor),
        },
    );
    append_pq(&mut fresh, &alice, pq_keys(&alice, Role::Owner));
    let refused_in_fresh = |body: LogBody| {
        let mut l = fresh.clone();
        append_pq(&mut l, &alice, body);
        LogState::verify(V, &anchor, &l).is_err()
    };
    assert!(!refused_in_fresh(pq_keys(&dave, Role::Viewer)));
    assert!(refused_in_fresh(pq_keys(&dave, Role::Editor)), "a role");
    assert!(refused_in_fresh(pq_keys(&rita, Role::Viewer)), "a role");
    assert!(!refused_in_fresh(pq_keys(&rita, Role::Editor)));
    assert!(refused_in_fresh(pq_keys(&dave2, Role::Viewer)), "a key");
    assert!(refused_in_fresh(pq_keys(&carol, Role::Viewer)), "nobody");
    assert!(refused_in_fresh(LogBody::PqKeys {
        member: member(&dave, Role::Viewer)
    }));
    assert!(refused_in_fresh(LogBody::PqKeys {
        member: LogMember::pending("dave", Role::Viewer).with_pq(Some(dave.secret.pq_public()))
    }));
    let malformed = AccountPq {
        ml_dsa_public: vec![0; 5],
        ..dave.secret.pq_public()
    };
    assert!(refused_in_fresh(LogBody::PqKeys {
        member: member(&dave, Role::Viewer).with_pq(Some(malformed))
    }));
    let other_suite = AccountPq {
        kem_suite: 0x0050,
        ..dave.secret.pq_public()
    };
    assert!(refused_in_fresh(LogBody::PqKeys {
        member: member(&dave, Role::Viewer).with_pq(Some(other_suite))
    }));
}

/// Rules 3 and 4: keys never change nor go, and once every owner has
/// keys, every new owner has them too.
#[test]
fn keys_never_change_and_owners_keep_them() {
    let (alice, bob, carol) = (person("alice"), person("bob"), person("carol"));
    let anchor = alice.secret.public();
    let mut log = created_pq(&alice);
    append_pq(
        &mut log,
        &alice,
        LogBody::Add {
            member: with_pq(&bob, Role::Editor),
        },
    );
    append_pq(
        &mut log,
        &alice,
        LogBody::Add {
            member: member(&carol, Role::Editor),
        },
    );
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert_eq!(s.pq("carol"), None);
    let refused = |log: &[LogEntry], body: LogBody| {
        let mut l = log.to_vec();
        append_pq(&mut l, &alice, body);
        LogState::verify(V, &anchor, &l).is_err()
    };
    // Rule 4: Carol, without keys, can't be made an owner by Alice.
    let make_carol = LogBody::MakeOwner {
        user_id: "carol".into(),
    };
    assert!(refused(&log, make_carol.clone()));
    let mut with_carols = log.clone();
    append_pq(&mut with_carols, &alice, pq_keys(&carol, Role::Editor));
    assert!(!refused(&with_carols, make_carol));
    // Rule 3: Bob removed, then back with other keys, or none.
    let mut gone = log.clone();
    append_pq(
        &mut gone,
        &alice,
        LogBody::Remove {
            user_id: "bob".into(),
        },
    );
    let mut changed = with_pq(&bob, Role::Viewer);
    changed.pq = Some(person("x").secret.pq_public());
    assert!(refused(&gone, LogBody::Add { member: changed }));
    assert!(refused(
        &gone,
        LogBody::Add {
            member: member(&bob, Role::Viewer)
        }
    ));
    assert!(!refused(
        &gone,
        LogBody::Add {
            member: with_pq(&bob, Role::Viewer)
        }
    ));
    // A new account key comes with its own post-quantum keys, never
    // without.
    let bob2 = Person {
        id: "bob".into(),
        secret: AccountSecret::generate(),
    };
    assert!(refused(
        &log,
        LogBody::Rekey {
            member: member(&bob2, Role::Editor)
        }
    ));
    assert!(!refused(
        &log,
        LogBody::Rekey {
            member: with_pq(&bob2, Role::Editor)
        }
    ));
    // In a vault from before, an owner without keys still makes owners
    // as before.
    let mut old = checkpointed(&alice, &[(&carol, Role::Editor)]);
    append(
        &mut old,
        &alice,
        LogBody::MakeOwner {
            user_id: "carol".into(),
        },
    );
    assert!(LogState::verify(V, &anchor, &old).is_ok());
}

/// Someone a note was shared with (their keys written down) who becomes
/// a member keeps their keys: the entry that adds them carries them.
#[test]
fn someone_a_note_was_shared_with_keeps_their_keys_as_a_member() {
    let (alice, rita) = (person("alice"), person("rita"));
    let anchor = alice.secret.public();
    let mut log = created_pq(&alice);
    append_pq(
        &mut log,
        &alice,
        LogBody::Share {
            object_id: "n1".into(),
            member: member(&rita, Role::Viewer),
        },
    );
    append_pq(&mut log, &alice, pq_keys(&rita, Role::Viewer));
    // Shared another note: with them.
    let mut other = log.clone();
    append_pq(
        &mut other,
        &alice,
        LogBody::Share {
            object_id: "n2".into(),
            member: member(&rita, Role::Editor),
        },
    );
    assert!(LogState::verify(V, &anchor, &other).is_err());
    let mut without = log.clone();
    append_pq(
        &mut without,
        &alice,
        LogBody::Add {
            member: member(&rita, Role::Viewer),
        },
    );
    assert!(LogState::verify(V, &anchor, &without).is_err());
    append_pq(
        &mut log,
        &alice,
        LogBody::Add {
            member: with_pq(&rita, Role::Viewer),
        },
    );
    let s = LogState::verify(V, &anchor, &log).unwrap();
    assert_eq!(s.pq("rita"), Some(&rita.secret.pq_public()));
    assert!(s.shares.is_empty());
}

/// People a single note is shared with: the proof carries the keys of
/// the owners on the way, and their entries are checked with them.
#[test]
fn an_owner_proof_carries_the_owners_keys() {
    let (alice, bob, carol, dave) = (
        person("alice"),
        person("bob"),
        person("carol"),
        person("dave"),
    );
    // A vault from before: keys in `PqKeys` entries.
    let mut log = checkpointed(&alice, &[(&bob, Role::Editor), (&dave, Role::Editor)]);
    append_pq(&mut log, &alice, pq_keys(&alice, Role::Owner));
    append_pq(&mut log, &alice, pq_keys(&dave, Role::Editor));
    append_pq(&mut log, &alice, pq_keys(&bob, Role::Editor));
    append_pq(
        &mut log,
        &alice,
        LogBody::MakeOwner {
            user_id: "bob".into(),
        },
    );
    append_pq(
        &mut log,
        &bob,
        LogBody::Add {
            member: with_pq(&carol, Role::Editor),
        },
    );
    append_pq(
        &mut log,
        &bob,
        LogBody::MakeOwner {
            user_id: "carol".into(),
        },
    );
    LogState::verify(V, &alice.secret.public(), &log).unwrap();
    let proof = owner_proof(&log, "carol");
    let seqs: Vec<u64> = proof.iter().map(|e| e.seq).collect();
    // Not Dave's keys: he's no owner on the way.
    assert_eq!(seqs, vec![0, 1, 3, 4, 5, 6]);
    let ok = check_owner_proof(V, Some("alice"), &proof, "carol").unwrap();
    assert_eq!(ok.pq, Some(carol.secret.pq_public()));
    let ok = check_owner_proof(V, Some("alice"), &owner_proof(&log, "bob"), "bob").unwrap();
    assert_eq!(ok.pq, Some(bob.secret.pq_public()));
    // A second half taken off where the proof gives the keys: refused.
    let mut stripped = proof.clone();
    stripped[4].pq_signature = None;
    assert!(check_owner_proof(V, Some("alice"), &stripped, "carol").is_err());
    // A `PqKeys` for someone with another key than the proof pinned.
    let mut forged = proof.clone();
    if let LogBody::PqKeys { member } = &mut forged[2].body {
        member.enc_public = vec![9; 32];
    }
    assert!(check_owner_proof(V, Some("alice"), &forged, "carol").is_err());

    // What a vault from before can't stop: the `PqKeys` entries left
    // out, and the second halves taken off with them, the proof passes
    // without keys (docs/security.md).
    let mut short: Vec<LogEntry> = proof
        .iter()
        .filter(|e| !matches!(e.body, LogBody::PqKeys { .. }))
        .cloned()
        .collect();
    for e in &mut short {
        e.pq_signature = None;
    }
    let ok = check_owner_proof(V, Some("alice"), &short, "carol");
    // Carol's own keys are in the entry that added her: her
    // signatures then still need both halves; Bob's no longer show.
    assert_eq!(ok.unwrap().pq, Some(carol.secret.pq_public()));

    // A vault made with keys: they're in the entries that make
    // someone a member and an owner, which a proof can't leave out.
    let mut log = created_pq(&alice);
    append_pq(
        &mut log,
        &alice,
        LogBody::Add {
            member: with_pq(&bob, Role::Editor),
        },
    );
    append_pq(
        &mut log,
        &alice,
        LogBody::MakeOwner {
            user_id: "bob".into(),
        },
    );
    append_pq(
        &mut log,
        &bob,
        LogBody::Add {
            member: with_pq(&carol, Role::Editor),
        },
    );
    append_pq(
        &mut log,
        &bob,
        LogBody::MakeOwner {
            user_id: "carol".into(),
        },
    );
    let proof = owner_proof(&log, "carol");
    assert_eq!(proof.len(), 5);
    assert!(check_owner_proof(V, Some("alice"), &proof, "carol").is_ok());
    let mut stripped = proof.clone();
    for e in &mut stripped {
        e.pq_signature = None;
    }
    assert!(check_owner_proof(V, Some("alice"), &stripped, "carol").is_err());
}

/// Apps check the keys a log gives people against their own and their
/// pins, as they do account keys; they pin whoever is new, and nothing
/// from a log they refuse.
#[test]
fn post_quantum_keys_in_a_log_are_checked_against_pins() {
    let (alice, bob, rita) = (person("alice"), person("bob"), person("rita"));
    let anchor = alice.secret.public();
    let mut log = created_pq(&alice);
    append_pq(
        &mut log,
        &alice,
        LogBody::Add {
            member: with_pq(&bob, Role::Editor),
        },
    );
    append_pq(
        &mut log,
        &alice,
        LogBody::Share {
            object_id: "n1".into(),
            member: with_pq(&rita, Role::Viewer),
        },
    );
    let s = LogState::verify(V, &anchor, &log).unwrap();
    let mut listed: Vec<&str> = s.pq_listed().map(|(u, _)| u).collect();
    listed.sort();
    assert_eq!(listed, vec!["alice", "bob", "rita"]);
    let fp = |p: &Person| p.secret.public().fingerprint();
    let account_pins = BTreeMap::from([
        ("alice".to_string(), fp(&alice)),
        ("rita".to_string(), fp(&rita)),
    ]);
    // Bob's app: its own keys match, Alice and Rita are pinned.
    let bob_pq = bob.secret.pq_public();
    let me = ("bob", &bob.secret.public(), &bob_pq);
    let mut pins = BTreeMap::new();
    assert_eq!(
        check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
        Ok(true)
    );
    assert_eq!(pins.len(), 2);
    assert!(!pins.contains_key("bob"));
    assert_eq!(
        check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
        Ok(false)
    );
    // Nobody's account key pinned: checked where pinned, nothing new.
    let mut none = BTreeMap::new();
    assert_eq!(
        check_pq_pins(s.pq_bindings(), me, &BTreeMap::new(), &mut none),
        Ok(false)
    );
    // An app whose own keys the log doesn't give: refused.
    let other = person("bob").secret.pq_public();
    let mut fresh = BTreeMap::new();
    assert_eq!(
        check_pq_pins(
            s.pq_bindings(),
            ("bob", &bob.secret.public(), &other),
            &account_pins,
            &mut fresh
        ),
        Err("bob".to_string())
    );
    assert!(fresh.is_empty(), "nothing pinned from a log refused");
    // Pinned otherwise: refused like a changed key.
    let mut pins = BTreeMap::from([("rita".to_string(), other.pin())]);
    assert_eq!(
        check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
        Err("rita".to_string())
    );
    assert_eq!(pins.len(), 1);
    // Keys that came with another account key than pinned are the
    // account key's own check (an account reset).
    let rita2 = Person {
        id: "rita".into(),
        secret: AccountSecret::generate(),
    };
    let reset = BTreeMap::from([("rita".to_string(), fp(&rita2))]);
    let mut pins = BTreeMap::from([("rita".to_string(), rita2.secret.pq_public().pin())]);
    assert_eq!(
        check_pq_pins(s.pq_bindings(), me, &reset, &mut pins),
        Ok(false)
    );

    // Someone gone since is checked too: Alice, who made the vault,
    // removed by Bob, whom she made an owner.
    let mut gone = log.clone();
    append_pq(
        &mut gone,
        &alice,
        LogBody::MakeOwner {
            user_id: "bob".into(),
        },
    );
    append_pq(
        &mut gone,
        &bob,
        LogBody::Remove {
            user_id: "alice".into(),
        },
    );
    let s = LogState::verify(V, &anchor, &gone).unwrap();
    assert!(s.pq_listed().all(|(u, _)| u != "alice"));
    let mut pins = BTreeMap::from([("alice".to_string(), other.pin())]);
    assert_eq!(
        check_pq_pins(s.pq_bindings(), me, &account_pins, &mut pins),
        Err("alice".to_string())
    );
    // In an owner proof too: the root's keys, not only the signer's.
    let proof = owner_proof(&gone, "bob");
    let proven = check_owner_proof(V, Some("alice"), &proof, "bob").unwrap();
    let carol = person("carol");
    let mut pins = BTreeMap::from([("alice".to_string(), other.pin())]);
    assert_eq!(
        check_pq_pins(
            proven.pq_bindings(),
            ("carol", &carol.secret.public(), &carol.secret.pq_public()),
            &account_pins,
            &mut pins
        ),
        Err("alice".to_string())
    );
}
