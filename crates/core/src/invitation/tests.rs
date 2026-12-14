use super::*;
use crate::memberlog::{LogBody, LogEntry, LogMember};
use crate::protocol::{InvitationAcceptance, PrincipalKind, PublicAccountKey};

struct Person {
    id: &'static str,
    secret: AccountSecret,
}

impl Person {
    fn new(id: &'static str) -> Person {
        Person {
            id,
            secret: AccountSecret::generate(),
        }
    }

    fn user(&self) -> PublicUser {
        let public = self.secret.public();
        PublicUser {
            id: self.id.into(),
            display_name: self.id.into(),
            email: Some(format!("{}@example.com", self.id)),
            kind: PrincipalKind::Human,
            account_key: Some(PublicAccountKey::new(
                self.id,
                1,
                &public,
                &self.secret.sign_account_key(self.id, 1),
            )),
        }
    }
}

const NOW: i64 = 1_800_000_000_000;

/// A vault created by `owner`, with `others` added as owners.
fn log(owner: &Person, others: &[&Person]) -> LogState {
    LogState::verify("v1", &owner.secret.public(), &entries(owner, others)).unwrap()
}

fn entries(owner: &Person, others: &[&Person]) -> Vec<LogEntry> {
    let first = LogEntry::sign(
        &owner.secret,
        owner.id,
        "v1",
        None,
        LogBody::Create {
            owner: LogMember::new(owner.id, Role::Owner, &owner.secret.public()),
            key_commit: vec![1; 32],
        },
        NOW,
    );
    let mut entries = vec![first];
    for p in others {
        for body in [
            LogBody::Add {
                member: LogMember::new(p.id, Role::Editor, &p.secret.public()),
            },
            LogBody::MakeOwner {
                user_id: p.id.into(),
            },
        ] {
            let e = LogEntry::sign(&owner.secret, owner.id, "v1", entries.last(), body, NOW);
            entries.push(e);
        }
    }
    entries
}

fn invite(by: &Person, to: Invitee, role: Role, object: Option<&str>) -> SentInvitation {
    let (user, email) = match to {
        Invitee::User(id) => (
            Some(PublicUser {
                id: id.into(),
                display_name: id.into(),
                email: None,
                kind: PrincipalKind::Human,
                account_key: None,
            }),
            None,
        ),
        Invitee::Email(a) => (None, Some(a.to_string())),
    };
    let mut inv = SentInvitation {
        id: "i1".into(),
        vault_id: "v1".into(),
        object_id: object.map(Into::into),
        user,
        email,
        role,
        invited_by: by.id.into(),
        created_at: NOW,
        expires_at: NOW + 14 * DAY_MS,
        signature: vec![],
        accepted: None,
        with_comments: false,
        pq_signature: None,
    };
    inv.signature = sign(&by.secret, &inv.terms().unwrap());
    inv
}

fn accept(inv: &mut SentInvitation, who: &Person) {
    let signature = sign_acceptance(&who.secret, &inv.terms().unwrap(), who.id);
    inv.accepted = Some(InvitationAcceptance {
        user: who.user(),
        accepted_at: NOW,
        signature,
        pq_signature: None,
    });
}

#[test]
fn addresses_are_kept_lowercased_and_checked() {
    assert_eq!(
        normalize_email("  Bob@Example.COM "),
        Some("bob@example.com".into())
    );
    for bad in [
        "",
        "bob",
        "@example.com",
        "bob@",
        "b ob@x.y",
        "a@b@c",
        "bob\n@x.y",
    ] {
        assert_eq!(normalize_email(bad), None, "{bad:?}");
    }
}

#[test]
fn an_accepted_invitation_from_an_owner_is_added() {
    let (alice, bob) = (Person::new("alice"), Person::new("bob"));
    let log = log(&alice, &[]);
    for to in [Invitee::Email("bob@example.com"), Invitee::User("bob")] {
        let mut inv = invite(&alice, to, Role::Editor, None);
        assert_eq!(
            check_accepted(&log, &inv, NOW, None, None).unwrap_err(),
            NotAdded::NotAccepted
        );
        accept(&mut inv, &bob);
        let (user, key) = check_accepted(&log, &inv, NOW, None, None).unwrap();
        assert_eq!(user.id, "bob");
        assert_eq!(key, bob.secret.public());
        // Pinned already: the same key.
        let fp = bob.secret.public().fingerprint();
        assert!(check_accepted(&log, &inv, NOW, Some(&fp), None).is_ok());
        // The recipient's side checks the inviter's signature too.
        let received = ReceivedInvitation {
            id: inv.id.clone(),
            vault_id: inv.vault_id.clone(),
            object_id: None,
            from: alice.user(),
            user_id: inv.user.as_ref().map(|u| u.id.clone()),
            email: inv.email.clone(),
            role: inv.role.clone(),
            created_at: inv.created_at,
            expires_at: inv.expires_at,
            signature: inv.signature.clone(),
            accepted: false,
            with_comments: false,
            pq_signature: None,
            acceptance_pq: false,
        };
        assert_eq!(received.verified_inviter(None), Some(alice.secret.public()));
        let mut other = received.clone();
        other.role = Role::Admin;
        assert_eq!(other.verified_inviter(None), None);
    }
    // Any owner's app adds them, for an invitation by any owner.
    let carol = Person::new("carol");
    let log = self::log(&alice, &[&carol]);
    let mut inv = invite(
        &carol,
        Invitee::Email("bob@example.com"),
        Role::Viewer,
        None,
    );
    accept(&mut inv, &bob);
    assert!(check_accepted(&log, &inv, NOW, None, None).is_ok());
    // A single note.
    let mut inv = invite(&alice, Invitee::User("bob"), Role::Viewer, Some("n1"));
    accept(&mut inv, &bob);
    assert!(check_accepted(&log, &inv, NOW, None, None).is_ok());
}

#[test]
fn no_server_makes_or_accepts_one() {
    let (alice, bob, mallory) = (
        Person::new("alice"),
        Person::new("bob"),
        Person::new("mallory"),
    );
    let log = log(&alice, &[]);
    let fresh = |to| {
        let mut inv = invite(&alice, to, Role::Editor, None);
        accept(&mut inv, &bob);
        inv
    };
    let refused = |inv: &SentInvitation, why| {
        assert_eq!(check_accepted(&log, inv, NOW, None, None).unwrap_err(), why);
    };

    // Signed by someone who isn't an owner (a member, or nobody the log knows).
    let mut inv = invite(&mallory, Invitee::User("bob"), Role::Editor, None);
    accept(&mut inv, &bob);
    refused(&inv, NotAdded::NotAnOwner);
    // Claimed to be by the owner, signed by someone else.
    let mut inv = fresh(Invitee::User("bob"));
    inv.signature = sign(&mallory.secret, &inv.terms().unwrap());
    refused(&inv, NotAdded::BadSignature);
    // Anything changed after signing: the role, the note, the address, the time.
    let mut inv = fresh(Invitee::Email("bob@example.com"));
    inv.role = Role::Admin;
    refused(&inv, NotAdded::BadSignature);
    let mut inv = fresh(Invitee::Email("bob@example.com"));
    inv.object_id = Some("n1".into());
    refused(&inv, NotAdded::BadSignature);
    let mut inv = fresh(Invitee::Email("bob@example.com"));
    inv.email = Some("mallory@example.com".into());
    refused(&inv, NotAdded::BadSignature);
    let mut inv = fresh(Invitee::Email("bob@example.com"));
    inv.created_at += 1;
    refused(&inv, NotAdded::BadSignature);
    let mut inv = fresh(Invitee::Email("bob@example.com"));
    inv.with_comments = true;
    refused(&inv, NotAdded::BadSignature);
    // For another vault.
    let mut inv = fresh(Invitee::User("bob"));
    inv.vault_id = "v2".into();
    refused(&inv, NotAdded::OtherVault);
    // Brought back long after: refused whatever its expiry says.
    let inv = fresh(Invitee::User("bob"));
    assert_eq!(
        check_accepted(&log, &inv, NOW + MAX_AGE_MS + 1, None, None).unwrap_err(),
        NotAdded::TooOld
    );
    assert!(check_accepted(&log, &inv, NOW + MAX_AGE_MS, None, None).is_ok());
    assert_eq!(
        check_accepted(&log, &inv, NOW - CLOCK_SKEW_MS - 1, None, None).unwrap_err(),
        NotAdded::TooOld
    );
    // Dated at either end of time (by whoever could sign it): too old
    // or from the future, never wrapped round to "just now".
    for created_at in [i64::MIN, i64::MAX] {
        let mut inv = invite(&alice, Invitee::User("bob"), Role::Editor, None);
        inv.created_at = created_at;
        inv.signature = sign(&alice.secret, &inv.terms().unwrap());
        accept(&mut inv, &bob);
        refused(&inv, NotAdded::TooOld);
    }
    assert!(in_time(NOW, NOW) && !in_time(NOW, i64::MIN) && !in_time(NOW, i64::MAX));
    // An invitation to bob's account, accepted by someone else.
    let mut inv = invite(&alice, Invitee::User("bob"), Role::Editor, None);
    accept(&mut inv, &mallory);
    refused(&inv, NotAdded::WrongPerson);
    // Accepted "by bob" with a key that isn't bob's: the acceptance must
    // be signed with the key wrapped to.
    let mut inv = fresh(Invitee::User("bob"));
    let a = inv.accepted.as_mut().unwrap();
    a.user.account_key = mallory.user().account_key.map(|mut k| {
        k.user_id = "bob".into();
        k
    });
    refused(&inv, NotAdded::BadKey);
    let mut inv = fresh(Invitee::User("bob"));
    let forged = sign_acceptance(&mallory.secret, &inv.terms().unwrap(), "bob");
    inv.accepted.as_mut().unwrap().signature = forged;
    refused(&inv, NotAdded::BadAcceptance);
    // An acceptance of another invitation.
    let mut inv = fresh(Invitee::User("bob"));
    let other = invite(&alice, Invitee::User("bob"), Role::Viewer, None);
    inv.accepted.as_mut().unwrap().signature =
        sign_acceptance(&bob.secret, &other.terms().unwrap(), "bob");
    refused(&inv, NotAdded::BadAcceptance);
    // A key other than the one pinned for them.
    let inv = fresh(Invitee::User("bob"));
    let fp = mallory.secret.public().fingerprint();
    assert_eq!(
        check_accepted(&log, &inv, NOW, Some(&fp), None).unwrap_err(),
        NotAdded::KeyChanged
    );
    // Roles invitations don't give.
    let mut inv = invite(&alice, Invitee::User("bob"), Role::Owner, None);
    accept(&mut inv, &bob);
    refused(&inv, NotAdded::BadRole);
    let mut inv = invite(&alice, Invitee::User("bob"), Role::Admin, Some("n1"));
    accept(&mut inv, &bob);
    refused(&inv, NotAdded::BadRole);
    // Names both an account and an address.
    let mut inv = fresh(Invitee::User("bob"));
    inv.email = Some("bob@example.com".into());
    refused(&inv, NotAdded::Malformed);
}

#[test]
fn an_owner_who_stepped_down_invites_no_one() {
    let (alice, carol, bob) = (
        Person::new("alice"),
        Person::new("carol"),
        Person::new("bob"),
    );
    let mut state = log(&alice, &[&carol]);
    let mut inv = invite(&carol, Invitee::User("bob"), Role::Editor, None);
    accept(&mut inv, &bob);
    assert!(check_accepted(&state, &inv, NOW, None, None).is_ok());
    let mut entries = entries(&alice, &[&carol]);
    let e = LogEntry::sign(
        &alice.secret,
        alice.id,
        "v1",
        entries.last(),
        LogBody::Role {
            user_id: "carol".into(),
            role: Role::Editor,
        },
        NOW,
    );
    entries.push(e);
    state = LogState::verify("v1", &alice.secret.public(), &entries).unwrap();
    assert_eq!(
        check_accepted(&state, &inv, NOW, None, None).unwrap_err(),
        NotAdded::NotAnOwner
    );
}

/// A vault whose log has its owners' post-quantum keys (#79).
fn log_pq(owner: &Person, others: &[&Person]) -> LogState {
    let with_pq = |p: &Person, role| {
        LogMember::new(p.id, role, &p.secret.public()).with_pq(Some(p.secret.pq_public()))
    };
    let first = LogEntry::sign_hybrid(
        &owner.secret,
        owner.id,
        "v1",
        None,
        LogBody::Create {
            owner: with_pq(owner, Role::Owner),
            key_commit: vec![1; 32],
        },
        NOW,
    );
    let mut entries = vec![first];
    for p in others {
        for body in [
            LogBody::Add {
                member: with_pq(p, Role::Editor),
            },
            LogBody::MakeOwner {
                user_id: p.id.into(),
            },
        ] {
            let e = LogEntry::sign_hybrid(&owner.secret, owner.id, "v1", entries.last(), body, NOW);
            entries.push(e);
        }
    }
    LogState::verify("v1", &owner.secret.public(), &entries).unwrap()
}

/// Both halves of the invitation where the log has the inviter's keys,
/// both of the acceptance with the person's own: otherwise nobody is
/// added (the design review's first scenario).
#[test]
fn with_post_quantum_keys_both_halves_are_needed() {
    let (alice, bob, mallory) = (
        Person::new("alice"),
        Person::new("bob"),
        Person::new("mallory"),
    );
    let log = log_pq(&alice, &[]);
    let bob_pq = bob.secret.pq_public();
    let hybrid = |inv: &mut SentInvitation, by: &Person| {
        let s = sign_hybrid(&by.secret, &inv.terms().unwrap());
        inv.signature = s.signature;
        inv.pq_signature = Some(s.pq_signature);
    };
    let accept_hybrid = |inv: &mut SentInvitation, who: &Person| {
        let s = sign_acceptance_hybrid(&who.secret, &inv.terms().unwrap(), who.id);
        inv.accepted = Some(InvitationAcceptance {
            user: who.user(),
            accepted_at: NOW,
            signature: s.signature,
            pq_signature: Some(s.pq_signature),
        });
    };
    let mut inv = invite(
        &alice,
        Invitee::Email("bob@example.com"),
        Role::Editor,
        None,
    );
    hybrid(&mut inv, &alice);
    accept_hybrid(&mut inv, &bob);
    assert!(check_accepted(&log, &inv, NOW, None, Some(&bob_pq)).is_ok());

    // An invitation "by Alice" with Ed25519 alone (a forgery, once
    // Ed25519 can be), genuinely accepted: nobody is added.
    let mut forged = inv.clone();
    forged.pq_signature = None;
    assert_eq!(
        check_accepted(&log, &forged, NOW, None, Some(&bob_pq)).unwrap_err(),
        NotAdded::BadSignature
    );
    // Its second half by someone else's key: nor.
    let mut other = inv.clone();
    other.pq_signature = Some(sign_hybrid(&mallory.secret, &inv.terms().unwrap()).pq_signature);
    assert_eq!(
        check_accepted(&log, &other, NOW, None, Some(&bob_pq)).unwrap_err(),
        NotAdded::BadSignature
    );
    // The acceptance without its second half, or by other keys than
    // the person's: nor.
    let mut half = inv.clone();
    half.accepted.as_mut().unwrap().pq_signature = None;
    assert_eq!(
        check_accepted(&log, &half, NOW, None, Some(&bob_pq)).unwrap_err(),
        NotAdded::BadAcceptance
    );
    assert_eq!(
        check_accepted(&log, &inv, NOW, None, Some(&mallory.secret.pq_public())).unwrap_err(),
        NotAdded::BadAcceptance
    );
    // A vault whose log has no keys for its inviter: Ed25519 alone, as
    // before.
    let old = self::log(&alice, &[]);
    assert!(check_accepted(&old, &forged, NOW, None, None).is_ok());

    // The person invited: a second half the invitation carries checks
    // out with the inviter's keys where pinned; one it lacks is taken
    // still (until #84).
    let received = ReceivedInvitation {
        id: inv.id.clone(),
        vault_id: inv.vault_id.clone(),
        object_id: None,
        from: alice.user(),
        user_id: None,
        email: inv.email.clone(),
        role: inv.role.clone(),
        created_at: inv.created_at,
        expires_at: inv.expires_at,
        signature: inv.signature.clone(),
        accepted: false,
        with_comments: false,
        pq_signature: inv.pq_signature.clone(),
        acceptance_pq: false,
    };
    let alice_pq = alice.secret.pq_public();
    assert!(received.verified_inviter(Some(&alice_pq)).is_some());
    let mut swapped = received.clone();
    swapped.pq_signature = other.pq_signature.clone();
    assert!(swapped.verified_inviter(Some(&alice_pq)).is_none());
    assert!(
        swapped.verified_inviter(None).is_some(),
        "nothing to check it with"
    );
    let mut without = received.clone();
    without.pq_signature = None;
    assert!(without.verified_inviter(Some(&alice_pq)).is_some());
}
