use super::*;
use notekpr_core::keys::VaultKey;
use notekpr_core::protocol::{PrincipalKind, PublicAccountKey, PublicUser};

struct P {
    id: String,
    secret: AccountSecret,
}

fn p(id: &str) -> P {
    P {
        id: id.into(),
        secret: AccountSecret::generate(),
    }
}

fn info(p: &P, role: Role, with_key: bool) -> MemberInfo {
    let public = p.secret.public();
    MemberInfo {
        user: PublicUser {
            id: p.id.clone(),
            display_name: p.id.clone(),
            email: None,
            kind: PrincipalKind::Human,
            account_key: with_key.then(|| {
                PublicAccountKey::new(&p.id, 1, &public, &p.secret.sign_account_key(&p.id, 1))
            }),
        },
        role,
        has_current_key: false,
        added_at: 0,
        added_by: None,
    }
}

fn vault(owner: &P) -> (MemberLog, VaultKeyring) {
    let mut ring = VaultKeyring::new("v");
    ring.insert(1, VaultKey::generate());
    let body = LogBody::Create {
        owner: LogMember::new(&owner.id, Role::Owner, &owner.secret.public()),
        key_commit: key_commitment("v", 1, ring.get(1).unwrap()),
    };
    let first = MemberLog::default()
        .next(&owner.secret, &owner.id, "v", body, 1)
        .unwrap();
    let log = MemberLog::verify("v", &owner.secret.public(), vec![first], None).unwrap();
    (log, ring)
}

fn push(log: &mut MemberLog, by: &P, body: LogBody, anchor: &AccountPublic) {
    let e = log.next(&by.secret, &by.id, "v", body, 2).unwrap();
    let mut entries = log.entries.clone();
    entries.push(e);
    *log = MemberLog::verify(
        "v",
        anchor,
        entries,
        log.head().as_ref().map(|(s, h)| (*s, h.as_slice())),
    )
    .unwrap();
}

#[test]
fn only_members_the_owner_vouched_for_are_trusted() {
    let (alice, bob, eve) = (p("alice"), p("bob"), p("eve"));
    let anchor = alice.secret.public();
    let (mut log, _) = vault(&alice);
    push(
        &mut log,
        &alice,
        LogBody::Add {
            member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
        },
        &anchor,
    );
    assert!(log.vouches_for(&info(&bob, Role::Editor, true)));
    assert!(
        !log.vouches_for(&info(&bob, Role::Viewer, true)),
        "other role"
    );
    assert!(
        !log.vouches_for(&info(&eve, Role::Editor, true)),
        "never added"
    );
    // The server swaps bob's key.
    let mut fake = info(&bob, Role::Editor, true);
    fake.user.account_key = info(&eve, Role::Editor, true)
        .user
        .account_key
        .map(|mut k| {
            k.user_id = "bob".into();
            k
        });
    assert!(!log.vouches_for(&fake));
    // A changed key (Bob reset his account) is told apart from someone
    // never added; an invalid one is neither.
    assert!(!log.key_changed(&fake));
    let reset = info(&p("bob"), Role::Editor, true);
    assert!(!log.vouches_for(&reset) && log.key_changed(&reset));
    assert!(!log.key_changed(&info(&bob, Role::Editor, true)));
    assert!(!log.key_changed(&info(&eve, Role::Editor, true)));
    let all = [
        info(&alice, Role::Owner, true),
        info(&bob, Role::Editor, true),
        info(&eve, Role::Editor, true),
    ];
    let bad: Vec<&str> = log
        .unvouched(&all)
        .iter()
        .map(|m| m.user.id.as_str())
        .collect();
    assert_eq!(bad, vec!["eve"]);
    // Without a log (older vaults) the list is taken as is.
    assert!(MemberLog::default().vouches_for(&info(&eve, Role::Editor, true)));
}

#[test]
fn pending_members_get_pinned_before_they_get_keys() {
    let (alice, bob) = (p("alice"), p("bob"));
    let anchor = alice.secret.public();
    let (mut log, _) = vault(&alice);
    push(
        &mut log,
        &alice,
        LogBody::Add {
            member: log_member("bob", Role::Viewer, None),
        },
        &anchor,
    );
    assert!(log.vouches_for(&info(&bob, Role::Viewer, false)));
    let now_with_keys = [info(&bob, Role::Viewer, true)];
    assert!(!log.vouches_for(&now_with_keys[0]));
    assert_eq!(log.to_pin(&now_with_keys).len(), 1);
    push(
        &mut log,
        &alice,
        LogBody::Rekey {
            member: log_member("bob", Role::Viewer, Some(&bob.secret.public())),
        },
        &anchor,
    );
    assert!(log.vouches_for(&now_with_keys[0]));
    assert!(log.to_pin(&now_with_keys).is_empty());
}

#[test]
fn keys_the_owner_never_committed_to_are_refused() {
    let alice = p("alice");
    let anchor = alice.secret.public();
    let (mut log, mut ring) = vault(&alice);
    assert_eq!(log.check_keyring(&ring), Ok(()));
    ring.insert(2, VaultKey::generate());
    assert_eq!(log.check_keyring(&ring), Err(KeyCheckError::Unannounced(2)));
    push(&mut log, &alice, rotation("v", &ring).unwrap(), &anchor);
    assert_eq!(log.check_keyring(&ring), Ok(()));
    let mut injected = VaultKeyring::new("v");
    injected.insert(1, ring.get(1).unwrap().clone());
    injected.insert(2, VaultKey::generate());
    assert_eq!(
        log.check_keyring(&injected),
        Err(KeyCheckError::Mismatch(2))
    );
}

#[test]
fn a_rolled_back_or_rewritten_log_is_noticed() {
    let (alice, bob) = (p("alice"), p("bob"));
    let anchor = alice.secret.public();
    let (mut log, _) = vault(&alice);
    push(
        &mut log,
        &alice,
        LogBody::Add {
            member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
        },
        &anchor,
    );
    let (seq, hash) = log.head().unwrap();
    // Served only the first entry again (rolled back), or nothing.
    let older = log.entries[..1].to_vec();
    assert!(MemberLog::verify("v", &anchor, older, Some((seq, &hash))).is_err());
    assert!(MemberLog::verify("v", &anchor, vec![], Some((seq, &hash))).is_err());
    assert!(MemberLog::verify("v", &anchor, log.entries.clone(), Some((seq, &hash))).is_ok());
}

/// A note's keys go only to whom the log has it shared with, in that role
/// and with that key: never to someone the server lists on its own.
#[test]
fn only_logged_recipients_get_a_notes_keys() {
    let (alice, bob, eve) = (p("alice"), p("bob"), p("eve"));
    let anchor = alice.secret.public();
    let share_of = |who: &P, role: Role| ObjectShareInfo {
        user: info(who, role.clone(), true).user,
        role,
        added_at: 0,
        added_by: None,
        has_current_key: false,
        key_signed: false,
        signed_by: None,
        key_pq_signed: false,
    };
    // Before the log, the server's word (vaults from before it).
    assert!(MemberLog::default().vouches_for_share("n", &share_of(&eve, Role::Viewer)));

    let (mut log, _) = vault(&alice);
    push(
        &mut log,
        &alice,
        share("n", "bob", Role::Viewer, &bob.secret.public()),
        &anchor,
    );
    assert!(log.vouches_for_share("n", &share_of(&bob, Role::Viewer)));
    // Not as an editor, not another note, not Eve.
    assert!(!log.vouches_for_share("n", &share_of(&bob, Role::Editor)));
    assert!(!log.vouches_for_share("m", &share_of(&bob, Role::Viewer)));
    assert!(!log.vouches_for_share("n", &share_of(&eve, Role::Viewer)));
    // Nor Bob with a key the log never pinned for him.
    let swapped = P {
        id: "bob".into(),
        secret: AccountSecret::generate(),
    };
    assert!(!log.vouches_for_share("n", &share_of(&swapped, Role::Viewer)));
    // Given again: in the role the log has, whatever the server says.
    assert_eq!(
        log.share_role("n", "bob", &Role::Editor),
        Some(Role::Viewer)
    );
    assert_eq!(log.share_role("n", "eve", &Role::Viewer), None);
}

/// The people a note is shared with take its key only from an owner:
/// one signed by someone who no longer is gets signed again, as does one
/// never signed; one an owner signed doesn't.
#[test]
fn a_key_signed_by_a_former_owner_is_signed_again() {
    let (alice, bob, carol) = (p("alice"), p("bob"), p("carol"));
    let anchor = alice.secret.public();
    let (mut log, _) = vault(&alice);
    for body in [
        LogBody::Add {
            member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
        },
        LogBody::MakeOwner {
            user_id: "bob".into(),
        },
        share("n", "carol", Role::Viewer, &carol.secret.public()),
    ] {
        push(&mut log, &alice, body, &anchor);
    }
    let mut ring = VaultKeyring::new("v");
    ring.insert(0x8000_0001, VaultKey::generate());
    let carols = |signed_by: Option<&str>| ObjectShareInfo {
        user: info(&carol, Role::Viewer, true).user,
        role: Role::Viewer,
        added_at: 0,
        added_by: None,
        has_current_key: true,
        key_signed: signed_by.is_some(),
        signed_by: signed_by.map(str::to_string),
        key_pq_signed: false,
    };
    let missing = |log: &MemberLog, signed_by| {
        missing_grant_signatures(
            &alice.secret,
            log,
            "v",
            "n",
            &ring,
            &[carols(signed_by)],
            false,
        )
    };
    assert!(missing(&log, Some("bob")).is_empty());
    assert!(missing(&log, Some("alice")).is_empty());
    assert_eq!(missing(&log, None).len(), 1);

    push(
        &mut log,
        &alice,
        LogBody::Role {
            user_id: "bob".into(),
            role: Role::Editor,
        },
        &anchor,
    );
    let again = missing(&log, Some("bob"));
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].user_id, "carol");
    assert!(missing(&log, Some("alice")).is_empty());

    // With the server taking hybrid signatures (#79): a grant without
    // its second half is signed again, with both, which check out with
    // the owner's ML-DSA key; one with both isn't.
    let lacking = carols(Some("alice"));
    let signed = missing_grant_signatures(&alice.secret, &log, "v", "n", &ring, &[lacking], true);
    assert_eq!(signed.len(), 1);
    let (epoch, key) = ring.current().unwrap();
    let ml_dsa = alice.secret.pq_public().ml_dsa_public;
    assert!(memberlog::verify_note_grant(
        &anchor,
        Some(&ml_dsa),
        "v",
        "n",
        "carol",
        epoch,
        key,
        &signed[0].signature,
        signed[0].pq_signature.as_deref(),
    ));
    let both = ObjectShareInfo {
        key_pq_signed: true,
        ..carols(Some("alice"))
    };
    assert!(
        missing_grant_signatures(&alice.secret, &log, "v", "n", &ring, &[both], true).is_empty()
    );
    // And `sign_grants` signs both halves then too.
    let mut env = [KeyEnvelope {
        user_id: "carol".into(),
        epoch,
        envelope: vec![],
        signature: None,
        pq_signature: None,
        signed_by: None,
    }];
    sign_grants(&alice.secret, "v", "n", &ring, &mut env, true);
    assert!(env[0].pq_signature.is_some());
    sign_grants(&alice.secret, "v", "n", &ring, &mut env, false);
    assert!(env[0].signature.is_some() && env[0].pq_signature.is_none());
}

/// A synced copy of the settings, even one saved as the newest, never
/// makes a device forget or change whom it trusts, nor take a log head
/// back.
#[test]
fn a_synced_copy_never_drops_what_this_device_trusts() {
    let map = |kv: &[(&str, &str)]| -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let mine = map(&[("bob", "fp-bob"), ("carol", "fp-carol")]);
    let mut theirs = map(&[("carol", "fp-other"), ("dave", "fp-dave")]);
    assert!(keep_known(&mut theirs, &mine));
    assert_eq!(
        theirs,
        map(&[
            ("bob", "fp-bob"),
            ("carol", "fp-carol"),
            ("dave", "fp-dave")
        ])
    );
    // Only a different one: ours is kept, but nothing lacked (nothing
    // to save again).
    let mut theirs = map(&[("bob", "fp-bob"), ("carol", "fp-other")]);
    assert!(!keep_known(&mut theirs, &mine));
    assert_eq!(theirs, mine);

    let head = |seq, h: u8| LogHead {
        seq,
        hash: vec![h; 32],
    };
    let mine: LogHeads = [("v".to_string(), head(4, 1)), ("w".to_string(), head(2, 1))].into();
    let mut theirs: LogHeads = [
        ("v".to_string(), head(3, 9)),
        ("w".to_string(), head(2, 9)),
        ("x".to_string(), head(1, 1)),
    ]
    .into();
    assert!(keep_heads(&mut theirs, &mine));
    assert_eq!(theirs["v"], head(4, 1), "never taken back");
    assert_eq!(theirs["w"], head(2, 1), "at the same position, ours");
    assert_eq!(theirs["x"], head(1, 1));
    let mut further: LogHeads = [("v".to_string(), head(5, 2))].into();
    keep_heads(&mut further, &mine);
    assert_eq!(further["v"], head(5, 2), "a further one stays");
    assert_eq!(further["w"], head(2, 1));
}

/// A device that never saw the vault knows where its log stood from the
/// synced heads: shown an older log, or none at all (a vault "from
/// before the log"), it refuses it.
#[test]
fn a_synced_head_holds_on_a_new_device() {
    let (alice, bob) = (p("alice"), p("bob"));
    let anchor = alice.secret.public();
    let (mut log, _) = vault(&alice);
    let mut heads = LogHeads::new();
    assert!(note_head(&mut heads, "v", log.head()));
    push(
        &mut log,
        &alice,
        LogBody::Add {
            member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
        },
        &anchor,
    );
    assert!(note_head(&mut heads, "v", log.head()));
    // An older head never replaces a further one.
    let first = log.entries[0].hash().to_vec();
    assert!(!note_head(&mut heads, "v", Some((0, first.clone()))));
    let head = heads["v"].clone();
    assert_eq!(head.seq, 1);

    let fresh = |entries| MemberLog::verify("v", &anchor, entries, None).unwrap();
    assert_eq!(fresh(log.entries.clone()).check_head(&head), Ok(()));
    assert_eq!(
        fresh(log.entries[..1].to_vec()).check_head(&head),
        Err(LogError::Fork(1))
    );
    assert_eq!(fresh(vec![]).check_head(&head), Err(LogError::Fork(1)));
    // Another history with the same length doesn't pass either.
    let (other, _) = vault(&alice);
    let mut other = other;
    push(
        &mut other,
        &alice,
        LogBody::Add {
            member: log_member("eve", Role::Editor, Some(&p("eve").secret.public())),
        },
        &anchor,
    );
    assert_eq!(
        fresh(other.entries).check_head(&head),
        Err(LogError::Fork(1))
    );

    // Saved on two devices: the further head of each vault stays.
    let mut theirs = LogHeads::new();
    note_head(&mut theirs, "v", Some((0, first)));
    note_head(&mut theirs, "w", Some((3, vec![7; 32])));
    merge_heads(&mut theirs, &heads);
    assert_eq!(theirs["v"], head);
    assert_eq!(theirs["w"].seq, 3);
}

#[test]
fn a_log_starts_once() {
    let alice = p("alice");
    let (log, ring) = vault(&alice);
    let cp = checkpoint(
        "v",
        &ring,
        &[("alice".into(), Role::Owner, Some(alice.secret.public()))],
    )
    .unwrap();
    assert!(
        log.next(&alice.secret, "alice", "v", cp.clone(), 3)
            .is_none()
    );
    assert!(
        MemberLog::default()
            .next(&alice.secret, "alice", "v", cp, 3)
            .is_some()
    );
    assert!(
        MemberLog::default()
            .next(
                &alice.secret,
                "alice",
                "v",
                LogBody::Remove {
                    user_id: "x".into()
                },
                3
            )
            .is_none()
    );
}

#[test]
fn a_removal_and_the_new_key_are_signed_one_after_the_other() {
    let (alice, bob) = (p("alice"), p("bob"));
    let anchor = alice.secret.public();
    let (mut log, mut ring) = vault(&alice);
    push(
        &mut log,
        &alice,
        LogBody::Add {
            member: log_member("bob", Role::Editor, Some(&bob.secret.public())),
        },
        &anchor,
    );
    ring.insert(2, VaultKey::generate());
    let remove = log.next(
        &alice.secret,
        "alice",
        "v",
        LogBody::Remove {
            user_id: "bob".into(),
        },
        3,
    );
    let rotate = log
        .next_after(
            &alice.secret,
            "alice",
            "v",
            remove.as_ref(),
            rotation("v", &ring).unwrap(),
            3,
        )
        .unwrap();
    let mut entries = log.entries.clone();
    entries.extend(remove);
    entries.push(rotate);
    let after = MemberLog::verify("v", &anchor, entries, None).unwrap();
    assert!(!after.vouches_for(&info(&bob, Role::Editor, true)));
    assert_eq!(after.check_keyring(&ring), Ok(()));
    // Without a log, neither is signed.
    let none = MemberLog::default();
    assert!(
        none.next_after(
            &alice.secret,
            "alice",
            "v",
            None,
            rotation("v", &ring).unwrap(),
            3
        )
        .is_none()
    );
}
