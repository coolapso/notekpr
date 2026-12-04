//! Repository tests against a real, migrated SQLite database (a temporary
//! file with the production settings: WAL, foreign keys).

use notekpr_core::protocol::{
    Allowance, InstanceSettings, Limit, MIB, ObjectKind, PublicAccountKey, Role, VaultKind,
};

use super::*;
use crate::access;
use crate::db::{self, Db};
use crate::error::AppError;

struct TestDb {
    db: Db,
    _dir: tempfile::TempDir,
}

async fn test_db() -> TestDb {
    let dir = tempfile::tempdir().unwrap();
    let db = db::connect(&dir.path().join("test.db")).await.unwrap();
    db::MIGRATOR.run(&db).await.unwrap();
    TestDb { db, _dir: dir }
}

const NOW: i64 = 1_000_000;

async fn human(db: &Db, id: &str) {
    let email = format!("{id}@example.org");
    users::insert_human(db, id, id, Some(email.as_str()), false, NOW)
        .await
        .unwrap();
}

async fn agent(db: &Db, id: &str, owner: &str) {
    agents::insert(db, id, id, owner, NOW).await.unwrap();
}

async fn account_key(db: &Db, user: &str) {
    let key = PublicAccountKey {
        user_id: user.into(),
        key_version: 1,
        enc_public: vec![1; 32],
        sign_public: vec![2; 32],
        signature: vec![3; 64],
    };
    users::insert_account_key(db, &key, Some(&b"recovery"[..]), NOW)
        .await
        .unwrap();
}

/// A vault owned by `owner` with `members` as `(user, role)`.
async fn vault(db: &Db, id: &str, owner: &str, members: &[(&str, Role)]) {
    assert!(
        vaults::insert(db, id, owner, b"meta", VaultKind::Regular, NOW)
            .await
            .unwrap()
    );
    assert!(
        vaults::insert_member(db, id, owner, &Role::Owner, owner, NOW)
            .await
            .unwrap()
    );
    for (u, r) in members {
        assert!(
            vaults::insert_member(db, id, u, r, owner, NOW)
                .await
                .unwrap()
        );
    }
}

/// Share note `o` of vault `v` with `user`.
async fn share(db: &Db, v: &str, o: &str, user: &str, role: Role) {
    shares::ensure_object(db, v, o, "owner", ObjectKind::Note, NOW)
        .await
        .unwrap();
    assert!(
        shares::insert(db, v, o, user, &role, "owner", NOW)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn member_roles_and_owner_only_rules() {
    let t = test_db().await;
    let db = &t.db;
    for u in ["owner", "ed", "view", "stranger"] {
        human(db, u).await;
    }
    vault(
        db,
        "v",
        "owner",
        &[("ed", Role::Editor), ("view", Role::Viewer)],
    )
    .await;

    assert_eq!(
        vaults::member_role(db, "v", "owner").await.unwrap(),
        Some(Role::Owner)
    );
    assert_eq!(
        vaults::member_role(db, "v", "ed").await.unwrap(),
        Some(Role::Editor)
    );
    assert_eq!(
        vaults::member_role(db, "v", "stranger").await.unwrap(),
        None
    );
    assert_eq!(
        vaults::member_role(db, "nope", "owner").await.unwrap(),
        None
    );

    // Non-members get 404, members without the right role 403.
    assert!(matches!(
        access::member_role(db, "v", "stranger").await,
        Err(AppError::NotFound)
    ));
    assert!(access::require_owner(db, "v", "owner").await.is_ok());
    assert!(matches!(
        access::require_owner(db, "v", "ed").await,
        Err(AppError::Forbidden(_))
    ));
    assert!(matches!(
        access::require_owner(db, "v", "stranger").await,
        Err(AppError::NotFound)
    ));
    assert_eq!(
        access::require_writer(db, "v", "ed").await.unwrap(),
        Role::Editor
    );
    assert!(matches!(
        access::require_writer(db, "v", "view").await,
        Err(AppError::Forbidden(_))
    ));

    // Inserting a member twice is reported, not an error.
    assert!(
        !vaults::insert_member(db, "v", "ed", &Role::Viewer, "owner", NOW)
            .await
            .unwrap()
    );
    assert!(
        !vaults::insert(db, "v", "ed", b"m", VaultKind::Regular, NOW)
            .await
            .unwrap()
    );

    assert_eq!(
        vaults::set_member_role(db, "v", "ed", &Role::Viewer)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        vaults::member_role(db, "v", "ed").await.unwrap(),
        Some(Role::Viewer)
    );
    assert_eq!(
        vaults::set_member_role(db, "v", "stranger", &Role::Editor)
            .await
            .unwrap(),
        0
    );

    // The owner can never be removed; others can.
    assert_eq!(vaults::delete_member(db, "v", "owner").await.unwrap(), 0);
    assert_eq!(vaults::delete_member(db, "v", "view").await.unwrap(), 1);
    assert_eq!(vaults::member_role(db, "v", "view").await.unwrap(), None);

    let mut ids = vaults::member_ids(db, "v").await.unwrap();
    ids.sort();
    assert_eq!(ids, ["ed", "owner"]);
    assert_eq!(
        vaults::list_for_member(db, "ed", &InstanceSettings::default())
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        vaults::list_for_member(db, "view", &InstanceSettings::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        vaults::get_for_member(db, "view", "v", &InstanceSettings::default())
            .await
            .unwrap()
            .is_none()
    );
    let info = vaults::get_for_member(db, "ed", "v", &InstanceSettings::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((info.role, info.member_count), (Role::Viewer, 2));

    // Deleting the vault removes every membership.
    vaults::delete(db, "v").await.unwrap();
    assert_eq!(vaults::member_role(db, "v", "owner").await.unwrap(), None);
}

#[tokio::test]
async fn quick_notes_are_once_per_person_and_count_their_notes() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    human(db, "bob").await;
    vault(db, "home", "alice", &[]).await;
    assert!(
        vaults::insert(db, "q", "alice", b"m", VaultKind::QuickNotes, NOW)
            .await
            .unwrap()
    );
    // A second one for the same person is refused by the database too.
    assert!(
        !vaults::insert(db, "q2", "alice", b"m", VaultKind::QuickNotes, NOW)
            .await
            .unwrap()
    );
    assert!(
        vaults::insert(db, "qb", "bob", b"m", VaultKind::QuickNotes, NOW)
            .await
            .unwrap()
    );
    assert_eq!(
        vaults::quick_notes_of(db, "alice")
            .await
            .unwrap()
            .as_deref(),
        Some("q")
    );
    assert!(vaults::is_quick_notes(db, "q").await.unwrap());
    assert!(!vaults::is_quick_notes(db, "home").await.unwrap());
    assert_eq!(
        vaults::kind_and_owner(db, "home").await.unwrap(),
        Some((VaultKind::Regular, "alice".to_string()))
    );
    // Quick notes are no vault for the limits.
    assert_eq!(users::owned_vaults(db, "alice").await.unwrap(), 1);
    assert_eq!(settings::vaults(db).await.unwrap(), 1);
    let mut owners = vaults::quick_notes_owners(db).await.unwrap();
    owners.sort();
    assert_eq!(owners, ["alice", "bob"]);

    // Notes are the objects other than the index and comments, until purged.
    for o in ["index", "n1", "n2", "c_n1"] {
        shares::ensure_object(db, "q", o, "alice", ObjectKind::Note, NOW)
            .await
            .unwrap();
    }
    assert_eq!(vaults::note_count(db, "q").await.unwrap(), 2);
    sqlx::query("UPDATE objects SET purged_at = 1 WHERE vault_id = 'q' AND id = 'n1'")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(vaults::note_count(db, "q").await.unwrap(), 1);
    assert_eq!(vaults::note_count(db, "qb").await.unwrap(), 0);
}

#[tokio::test]
async fn drawings_count_per_vault() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    human(db, "bob").await;
    vault(db, "home", "alice", &[("bob", Role::Editor)]).await;
    vault(db, "bobs", "bob", &[]).await;
    assert!(
        vaults::insert(db, "q", "alice", b"m", VaultKind::QuickNotes, NOW)
            .await
            .unwrap()
    );

    // The vault's, whoever made them, until deleted for good.
    for (v, o, by, kind) in [
        ("home", "a", "alice", ObjectKind::Drawing),
        ("home", "b", "bob", ObjectKind::Drawing),
        ("home", "n", "alice", ObjectKind::Note),
        ("bobs", "e", "bob", ObjectKind::Drawing),
    ] {
        shares::ensure_object(db, v, o, by, kind, NOW)
            .await
            .unwrap();
    }
    // Made once: a later kind changes nothing.
    shares::ensure_object(db, "home", "n", "alice", ObjectKind::Drawing, NOW)
        .await
        .unwrap();
    assert_eq!(
        shares::kind(db, "home", "n").await.unwrap(),
        Some(ObjectKind::Note)
    );
    assert_eq!(vaults::drawing_count(db, "home").await.unwrap(), 2);
    assert_eq!(vaults::drawing_count(db, "bobs").await.unwrap(), 1);
    sqlx::query("UPDATE objects SET purged_at = 1 WHERE vault_id = 'home' AND id = 'a'")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(vaults::drawing_count(db, "home").await.unwrap(), 1);
    assert_eq!(
        shares::kind(db, "home", "a").await.unwrap(),
        Some(ObjectKind::Drawing)
    );

    // Each vault may have its own limit; quick notes may not.
    assert_eq!(
        vaults::drawing_allowance(db, "home").await.unwrap(),
        Allowance::Default
    );
    assert_eq!(
        vaults::set_drawing_allowance(db, "home", Allowance::Max(3))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        vaults::drawing_allowance(db, "home").await.unwrap(),
        Allowance::Max(3)
    );
    assert_eq!(
        vaults::set_drawing_allowance(db, "q", Allowance::Max(3))
            .await
            .unwrap(),
        0
    );
    // Whose apps hear of a change of the instance's limit: members of
    // vaults, not of quick notes alone.
    let mut members = vaults::regular_members(db).await.unwrap();
    members.sort();
    assert_eq!(members, ["alice", "bob"]);
}

/// What a vault's content takes, counted from scratch: payloads and sizes
/// of what wasn't deleted for good.
async fn recount(db: &Db, v: &str) -> u64 {
    let n: i64 = sqlx::query_scalar(
        "SELECT
           (SELECT COALESCE(SUM(length(payload)), 0) FROM updates u WHERE u.vault_id = ?1
              AND NOT EXISTS (SELECT 1 FROM objects o WHERE o.vault_id = ?1 AND o.id = u.object_id AND o.purged_at IS NOT NULL))
         + (SELECT COALESCE(SUM(size), 0) FROM snapshots s WHERE s.vault_id = ?1
              AND NOT EXISTS (SELECT 1 FROM objects o WHERE o.vault_id = ?1 AND o.id = s.object_id AND o.purged_at IS NOT NULL))
         + (SELECT COALESCE(SUM(size), 0) FROM attachments WHERE vault_id = ?1 AND purged_at IS NULL)",
    )
    .bind(v)
    .fetch_one(db)
    .await
    .unwrap();
    n as u64
}

/// `vaults.storage_bytes` follows every way content comes and goes (the
/// schema's triggers), whichever query does it.
#[tokio::test]
async fn vault_storage_counts_what_the_vault_holds() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    vault(db, "v", "alice", &[]).await;
    vault(db, "w", "alice", &[]).await;
    let used =
        |v: &'static str| async move { vaults::storage(db, v).await.unwrap().unwrap().bytes };
    let exec = |q: &'static str| async move { sqlx::query(q).execute(db).await.unwrap() };
    let check = |expected: u64| async move {
        assert_eq!(used("v").await, expected);
        assert_eq!(recount(db, "v").await, expected);
        assert_eq!(used("w").await, 7, "another vault's size stays");
    };
    assert_eq!(used("v").await, 0);

    for o in ["a", "b"] {
        shares::ensure_object(db, "v", o, "alice", ObjectKind::Note, NOW)
            .await
            .unwrap();
    }
    exec(
        "INSERT INTO updates (vault_id, seq, object_id, client_update_id, author_id, payload, created_at)
         VALUES ('v', 1, 'a', 'u1', 'alice', zeroblob(100), 0), ('v', 2, 'a', 'u2', 'alice', zeroblob(200), 0),
                ('v', 3, 'b', 'u3', 'alice', zeroblob(50), 0),
                ('v', 4, 'new', 'u4', 'alice', zeroblob(10), 0),
                ('w', 1, 'x', 'u1', 'alice', zeroblob(7), 0)",
    )
    .await;
    exec(
        "INSERT INTO snapshots (id, vault_id, object_id, covers_seq, author_id, payload, size, created_at)
         VALUES ('s1', 'v', 'a', 1, 'alice', zeroblob(300), 300, 0), ('s2', 'v', 'a', 2, 'alice', zeroblob(30), 30, 0)",
    )
    .await;
    check(690).await;
    attachments::insert(db, "v", "f1", "alice", &[0; 1000], NOW)
        .await
        .unwrap();
    attachments::insert(db, "v", "f2", "alice", &[0; 5], NOW)
        .await
        .unwrap();
    check(1695).await;

    // A snapshot prunes the updates the previous one covered, and retention
    // drops old snapshots.
    exec("DELETE FROM updates WHERE vault_id = 'v' AND object_id = 'a' AND seq <= 1").await;
    exec("DELETE FROM snapshots WHERE id = 's1'").await;
    check(1295).await;

    // Deleted for good: no longer counted, back with an undo, and not
    // counted twice when erased.
    exec("UPDATE objects SET purged_at = 5, purged_seq = 5 WHERE vault_id = 'v' AND id = 'a'")
        .await;
    check(1065).await;
    exec("UPDATE objects SET purged_at = 6 WHERE vault_id = 'v' AND id = 'a'").await;
    check(1065).await;
    exec(
        "UPDATE objects SET purged_at = NULL, purged_seq = NULL WHERE vault_id = 'v' AND id = 'a'",
    )
    .await;
    check(1295).await;
    exec("UPDATE objects SET purged_at = 7 WHERE vault_id = 'v' AND id = 'a'").await;
    exec("DELETE FROM updates WHERE vault_id = 'v' AND object_id = 'a'").await;
    exec("DELETE FROM snapshots WHERE vault_id = 'v' AND object_id = 'a'").await;
    check(1065).await;

    assert!(attachments::purge(db, "v", "f1", 10).await.unwrap());
    assert!(attachments::purge(db, "v", "f1", 11).await.unwrap());
    check(65).await;
    assert!(attachments::restore(db, "v", "f1", 0).await.unwrap());
    check(1065).await;
    assert!(attachments::purge(db, "v", "f1", 12).await.unwrap());
    assert_eq!(attachments::erase_purged_before(db, 13).await.unwrap(), 1);
    check(65).await;
    assert_eq!(attachments::delete(db, "v", "f2").await.unwrap(), 1);
    check(60).await;

    // Deleting the vault takes everything with it.
    exec("DELETE FROM vaults WHERE id = 'v'").await;
    assert!(vaults::storage(db, "v").await.unwrap().is_none());
    assert_eq!(used("w").await, 7);
}

/// The count behind `notekpr_vaults_full`: each vault against its own limit,
/// else the instance's for its kind; quick notes against their owner's.
#[tokio::test]
async fn full_vaults_are_counted_against_their_own_limit_or_the_default() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    let mib = MIB as i64;
    let set = |v: &'static str, bytes: i64, own: Option<i64>| async move {
        sqlx::query("UPDATE vaults SET storage_bytes = ?, storage_allowance = ? WHERE id = ?")
            .bind(bytes)
            .bind(own)
            .bind(v)
            .execute(db)
            .await
            .unwrap();
    };
    for (v, bytes, own) in [
        ("default_under", 2 * mib - 1, None),
        ("default_at", 2 * mib, None),
        ("own_under", 3 * mib, Some(5)),
        ("own_at", 5 * mib, Some(5)),
        ("own_small", 1, Some(0)),
        ("own_unlimited", 9 * mib, Some(-1)),
        ("own_huge", i64::MAX, Some(i64::MAX)),
    ] {
        vault(db, v, "alice", &[]).await;
        set(v, bytes, own).await;
    }
    // Quick notes: bob's on the instance's limit for them, carl's and
    // dave's on their own.
    for (who, q, bytes, own) in [
        ("bob", "q_bob", 3 * mib, None),
        ("carl", "q_carl", 4 * mib, Some(5)),
        ("dave", "q_dave", 1, Some(0)),
    ] {
        human(db, who).await;
        assert!(
            vaults::insert(db, q, who, b"meta", VaultKind::QuickNotes, NOW)
                .await
                .unwrap()
        );
        set(q, bytes, None).await;
        users::set_quick_notes_storage_allowance(db, who, allowance(own))
            .await
            .unwrap();
    }
    let limits = |per_vault: Limit, quick_notes: Limit| InstanceSettings {
        storage_per_vault_mb: per_vault,
        quick_notes_storage_mb: quick_notes,
        ..Default::default()
    };
    let full = |l: InstanceSettings| async move { vaults::full_count(db, &l).await.unwrap() };
    // default_at, own_at, own_small (own_huge holds just under its limit);
    // q_bob and q_dave.
    assert_eq!(full(limits(Limit::Max(2), Limit::Max(3))).await, 5);
    // default_under too; q_bob follows the quick notes' limit, not this one.
    assert_eq!(full(limits(Limit::Max(1), Limit::Unlimited)).await, 5);
    assert_eq!(full(limits(Limit::Max(1), Limit::Max(3))).await, 6);
    // Only the vaults' own limits.
    assert_eq!(full(limits(Limit::Unlimited, Limit::Unlimited)).await, 3);
}

#[tokio::test]
async fn object_access_through_membership_or_a_share() {
    let t = test_db().await;
    let db = &t.db;
    for u in ["owner", "ed", "bob", "carol"] {
        human(db, u).await;
    }
    vault(db, "v", "owner", &[("ed", Role::Editor)]).await;
    share(db, "v", "note", "bob", Role::Viewer).await;

    assert_eq!(
        access::object_access(db, "v", "note", "ed").await.unwrap(),
        (Role::Editor, true)
    );
    assert_eq!(
        access::object_access(db, "v", "note", "bob").await.unwrap(),
        (Role::Viewer, false)
    );
    // A share reaches only its own note, never another one or the vault.
    assert!(matches!(
        access::object_access(db, "v", "other", "bob").await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        access::member_role(db, "v", "bob").await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        access::object_access(db, "v", "note", "carol").await,
        Err(AppError::NotFound)
    ));

    assert!(
        !shares::insert(db, "v", "note", "bob", &Role::Editor, "owner", NOW)
            .await
            .unwrap()
    );
    assert_eq!(
        shares::set_role(db, "v", "note", "bob", &Role::Editor)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        shares::role(db, "v", "note", "bob").await.unwrap(),
        Some(Role::Editor)
    );
    assert_eq!(
        shares::set_role(db, "v", "note", "carol", &Role::Editor)
            .await
            .unwrap(),
        0
    );

    // Purged notes grant nothing, even while the share row still exists.
    sqlx::query("UPDATE objects SET purged_at = 1 WHERE vault_id = 'v' AND id = 'note'")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(shares::role(db, "v", "note", "bob").await.unwrap(), None);
    assert!(shares::shared_with(db, "bob").await.unwrap().is_empty());
    assert!(shares::exportable(db, "bob").await.unwrap().is_empty());
    sqlx::query("UPDATE objects SET purged_at = NULL WHERE vault_id = 'v' AND id = 'note'")
        .execute(db)
        .await
        .unwrap();

    let listed = shares::shared_with(db, "bob").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (
            listed[0].object_id.as_str(),
            listed[0].vault_owner_id.as_str()
        ),
        ("note", "owner")
    );
    assert_eq!(
        shares::of_user(db, "bob").await.unwrap(),
        [("v".to_string(), "note".to_string())]
    );
    assert_eq!(
        shares::in_vault(db, "v").await.unwrap(),
        [("bob".to_string(), "note".to_string())]
    );

    // Membership supersedes shares; exports don't list the note twice.
    vaults::insert_member(db, "v", "bob", &Role::Viewer, "owner", NOW)
        .await
        .unwrap();
    assert!(shares::exportable(db, "bob").await.unwrap().is_empty());
    shares::delete_in_vault_for(db, "v", "bob").await.unwrap();
    assert_eq!(shares::role(db, "v", "note", "bob").await.unwrap(), None);
    assert_eq!(shares::delete(db, "v", "note", "bob").await.unwrap(), 0);
}

#[tokio::test]
async fn people_connected_through_vaults_or_notes() {
    let t = test_db().await;
    let db = &t.db;
    for u in ["owner", "ed", "bob", "carol"] {
        human(db, u).await;
    }
    vault(db, "v", "owner", &[("ed", Role::Editor)]).await;
    share(db, "v", "note", "bob", Role::Viewer).await;

    assert!(users::share_a_vault(db, "owner", "ed").await.unwrap());
    assert!(!users::share_a_vault(db, "owner", "bob").await.unwrap());
    // Members know whom the vault's notes are shared with.
    assert!(users::share_a_note(db, "ed", "bob").await.unwrap());
    assert!(users::share_a_note(db, "owner", "bob").await.unwrap());
    // The recipient knows the owner (who shared it, too), not other members.
    assert!(users::share_a_note(db, "bob", "owner").await.unwrap());
    assert!(!users::share_a_note(db, "bob", "ed").await.unwrap());
    assert!(!users::share_a_note(db, "bob", "carol").await.unwrap());
    assert!(!users::share_a_note(db, "owner", "ed").await.unwrap());
    // Once ed writes a comment on it, the recipient knows him.
    sqlx::query(
        "INSERT INTO updates (vault_id, seq, object_id, client_update_id, author_id, payload, created_at)
         VALUES ('v', 1, 'c_note', 'u1', 'ed', zeroblob(10), 0)",
    )
    .execute(db)
    .await
    .unwrap();
    assert!(users::share_a_note(db, "bob", "ed").await.unwrap());
}

#[tokio::test]
async fn key_envelopes_are_per_member_and_per_note() {
    let t = test_db().await;
    let db = &t.db;
    for u in ["owner", "ed", "bob"] {
        human(db, u).await;
    }
    account_key(db, "owner").await;
    account_key(db, "bob").await;
    vault(db, "v", "owner", &[("ed", Role::Editor)]).await;
    keys::insert_vault_key(db, "v", 1, "owner", b"o1", "owner", NOW)
        .await
        .unwrap();
    keys::insert_vault_key(db, "v", 1, "ed", b"e1", "owner", NOW)
        .await
        .unwrap();
    keys::put_vault_key(db, "v", 1, "ed", b"e1b", "owner", NOW)
        .await
        .unwrap();

    let k = keys::vault_keys(db, "v", "ed").await.unwrap();
    assert_eq!(k.current_epoch, 1);
    assert_eq!(k.envelopes.len(), 1);
    assert_eq!(k.envelopes[0].envelope, b"e1b");
    assert!(k.objects.is_empty());

    // Only members with account keys must receive vault keys.
    assert_eq!(
        vaults::member_ids_with_account_keys(db, "v").await.unwrap(),
        ["owner"]
    );

    keys::delete_vault_keys_of(db, "v", "ed").await.unwrap();
    assert!(
        keys::vault_keys(db, "v", "ed")
            .await
            .unwrap()
            .envelopes
            .is_empty()
    );

    // A note that isn't individually shared has no document keys.
    assert!(matches!(
        keys::document_keys(&t.db, "v", "note", "bob", Role::Viewer, false).await,
        Err(AppError::NotFound)
    ));
    share(db, "v", "note", "bob", Role::Viewer).await;
    let doc = 0x8000_0001_i64;
    shares::set_document_epoch(db, "v", "note", doc, b"title", NOW)
        .await
        .unwrap();
    keys::insert_document_key(db, "v", "note", doc, "", b"wrapped", "owner", NOW)
        .await
        .unwrap();
    keys::insert_document_key(db, "v", "note", doc, "bob", b"for-bob", "owner", NOW)
        .await
        .unwrap();
    let dk = keys::document_keys(db, "v", "note", "bob", Role::Viewer, false)
        .await
        .unwrap();
    assert_eq!(dk.current_epoch, doc as u32);
    assert_eq!(dk.envelopes.len(), 1);
    assert_eq!(dk.envelopes[0].envelope, b"for-bob");
    assert_eq!(dk.encrypted_meta.as_deref(), Some(&b"title"[..]));
    // Members get the copy wrapped under the vault key.
    let vk = keys::vault_keys(db, "v", "owner").await.unwrap();
    assert_eq!(vk.objects.len(), 1);
    assert_eq!(vk.objects[0].envelope, b"wrapped");
    assert_eq!(
        shares::recipient_ids_with_account_keys(db, "v", "note")
            .await
            .unwrap(),
        ["bob"]
    );
    let r = shares::recipients(db, "v", "note", doc).await.unwrap();
    assert!(r[0].has_current_key);
    let r = shares::recipients(db, "v", "note", doc + 1).await.unwrap();
    assert!(!r[0].has_current_key);

    keys::delete_document_keys_of(db, "v", "note", "bob")
        .await
        .unwrap();
    let dk = keys::document_keys(db, "v", "note", "bob", Role::Viewer, false)
        .await
        .unwrap();
    assert!(dk.envelopes.is_empty());
}

#[tokio::test]
async fn devices_belong_to_one_account() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    human(db, "mallory").await;

    assert!(
        devices::insert(db, "d1", "alice", "laptop", &[7; 32], None, None, None, NOW)
            .await
            .unwrap()
    );
    assert!(
        !devices::insert(db, "d1", "mallory", "x", &[8; 32], None, None, None, NOW)
            .await
            .unwrap()
    );
    assert_eq!(devices::count_pending(db, "alice").await.unwrap(), 1);
    assert_eq!(
        devices::owner_unless_revoked(db, "d1").await.unwrap(),
        Some("alice".to_string())
    );

    // Another account can't see, rename, approve or revoke it.
    assert!(
        devices::envelope(db, "d1", "mallory")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        devices::public_key(db, "d1", "mallory")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        devices::rename(db, "d1", "mallory", "mine").await.unwrap(),
        0
    );
    assert_eq!(devices::revoke(db, "d1", "mallory", NOW).await.unwrap(), 0);
    assert!(devices::list(db, "mallory", None).await.unwrap().is_empty());

    let (status, key, kem) = devices::public_key(db, "d1", "alice")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((status.as_str(), key, kem), ("pending", vec![7; 32], None));
    // A pending device isn't upgraded (#77): it's approved with its key.
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(
        devices::set_kem(&mut conn, "d1", "alice", b"kem", b"sig", b"env2")
            .await
            .unwrap(),
        devices::KemSet::NotActive
    );
    devices::activate(db, "d1", b"env", None, NOW)
        .await
        .unwrap();
    assert_eq!(
        devices::envelope(db, "d1", "alice").await.unwrap(),
        Some(("active".to_string(), Some(b"env".to_vec())))
    );
    // Its upgrade: only its account's, the same key again, never another.
    assert_eq!(
        devices::set_kem(&mut conn, "d1", "mallory", b"kem", b"sig", b"env2")
            .await
            .unwrap(),
        devices::KemSet::NotActive
    );
    for _ in 0..2 {
        assert_eq!(
            devices::set_kem(&mut conn, "d1", "alice", b"kem", b"sig", b"env2")
                .await
                .unwrap(),
            devices::KemSet::Done
        );
    }
    assert_eq!(
        devices::set_kem(&mut conn, "d1", "alice", b"other", b"sig", b"env3")
            .await
            .unwrap(),
        devices::KemSet::Other
    );
    drop(conn);
    assert_eq!(
        devices::list(db, "alice", None).await.unwrap()[0].kem_public,
        Some(b"kem".to_vec())
    );
    devices::activate(db, "d1", b"env", None, NOW)
        .await
        .unwrap();
    assert_eq!(
        devices::envelope(db, "d1", "alice").await.unwrap(),
        Some(("active".to_string(), Some(b"env".to_vec())))
    );
    let list = devices::list(db, "alice", Some("d1")).await.unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].current);

    // Revoking drops the envelope and hides the device everywhere.
    assert_eq!(devices::revoke(db, "d1", "alice", NOW).await.unwrap(), 1);
    assert_eq!(devices::revoke(db, "d1", "alice", NOW).await.unwrap(), 0);
    assert_eq!(devices::owner_unless_revoked(db, "d1").await.unwrap(), None);
    assert_eq!(
        devices::envelope(db, "d1", "alice").await.unwrap(),
        Some(("revoked".to_string(), None))
    );
    assert!(devices::list(db, "alice", None).await.unwrap().is_empty());
    assert_eq!(devices::rename(db, "d1", "alice", "x").await.unwrap(), 0);
}

#[tokio::test]
async fn sessions_are_found_by_token_hash_and_revoked_per_account() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    human(db, "bob").await;
    agent(db, "bot", "alice").await;
    devices::insert(
        db,
        "d1",
        "alice",
        "laptop",
        &[7; 32],
        None,
        Some(&b"e"[..]),
        None,
        NOW,
    )
    .await
    .unwrap();

    let far = NOW + 1_000_000;
    sessions::insert(
        db,
        "s1",
        b"hash1",
        "alice",
        "web",
        Some("browser"),
        NOW,
        far,
    )
    .await
    .unwrap();
    sessions::insert(db, "s2", b"hash2", "alice", "cli", None, NOW, far)
        .await
        .unwrap();
    sessions::insert(
        db,
        "s3",
        b"hash3",
        "bot",
        "agent",
        Some("agent_x"),
        NOW,
        far,
    )
    .await
    .unwrap();
    sessions::insert(db, "old", b"hash4", "alice", "web", None, NOW, NOW + 1)
        .await
        .unwrap();
    sessions::bind_device(db, "s1", "d1").await.unwrap();

    assert!(
        sessions::by_token_hash(db, b"unknown")
            .await
            .unwrap()
            .is_none()
    );
    let s = sessions::by_token_hash(db, b"hash1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (s.id.as_str(), s.user_id.as_str(), s.device_id.as_deref()),
        ("s1", "alice", Some("d1"))
    );
    assert_eq!((s.user_kind.as_str(), s.kind.as_str()), ("human", "web"));
    assert!(!s.disabled && !s.owner_disabled && s.revoked_at.is_none());

    // An agent's session reflects its owner's account state.
    let a = sessions::by_token_hash(db, b"hash3")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (a.user_kind.as_str(), a.owner_id.as_deref()),
        ("agent", Some("alice"))
    );
    assert!(!a.owner_disabled);
    users::set_disabled(db, "alice", true).await.unwrap();
    let a = sessions::by_token_hash(db, b"hash3")
        .await
        .unwrap()
        .unwrap();
    assert!(a.owner_disabled && !a.disabled);
    assert_eq!(
        sessions::unrevoked_of_agents(db, "alice").await.unwrap(),
        [("bot".to_string(), "s3".to_string())]
    );

    // Only the session's own account can revoke it.
    assert_eq!(sessions::revoke(db, "s2", "bob", NOW).await.unwrap(), 0);
    assert_eq!(sessions::revoke(db, "s2", "alice", NOW).await.unwrap(), 1);
    assert_eq!(sessions::revoke(db, "s2", "alice", NOW).await.unwrap(), 0);
    let s2 = sessions::by_token_hash(db, b"hash2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s2.revoked_at, Some(NOW));

    // Live sessions only: not revoked, not expired; the caller's is marked.
    let live = sessions::list_active(db, "alice", "s1", NOW + 10)
        .await
        .unwrap();
    assert_eq!(live.len(), 1);
    assert!(live[0].current && live[0].id == "s1");

    assert_eq!(
        sessions::revoke_for_device(db, "d1", NOW).await.unwrap(),
        ["s1"]
    );
    assert_eq!(
        sessions::revoke_for_credential(db, "bot", "other", NOW)
            .await
            .unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        sessions::revoke_for_credential(db, "bot", "agent_x", NOW)
            .await
            .unwrap(),
        ["s3"]
    );
    let mut left = sessions::unrevoked_ids(db, "alice").await.unwrap();
    left.sort();
    assert_eq!(left, ["old"]);
    assert_eq!(
        sessions::revoke_for_user(db, "alice", NOW).await.unwrap(),
        ["old"]
    );

    // Old sessions are forgotten eventually.
    sessions::delete_ended_before(db, NOW + 1).await.unwrap();
    assert!(
        sessions::by_token_hash(db, b"hash1")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn dev_sessions_end_by_issuer() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "dev").await;
    human(db, "real").await;
    users::insert_identity(db, "dev-issuer", "dev", "dev", NOW)
        .await
        .unwrap();
    users::insert_identity(db, "https://idp", "real", "real", NOW)
        .await
        .unwrap();
    assert_eq!(
        users::identity_user(db, "dev-issuer", "dev").await.unwrap(),
        Some("dev".to_string())
    );
    assert_eq!(
        users::identity_user(db, "https://idp", "dev")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        users::count_humans(db, "dev-issuer", true).await.unwrap(),
        1
    );
    assert_eq!(
        users::count_humans(db, "dev-issuer", false).await.unwrap(),
        1
    );
    sessions::insert(db, "a", b"a", "dev", "web", None, NOW, NOW + 10)
        .await
        .unwrap();
    sessions::insert(db, "b", b"b", "real", "web", None, NOW, NOW + 10)
        .await
        .unwrap();
    assert_eq!(
        sessions::revoke_for_issuer(db, "dev-issuer", NOW)
            .await
            .unwrap(),
        1
    );
    assert!(
        sessions::by_token_hash(db, b"a")
            .await
            .unwrap()
            .unwrap()
            .revoked_at
            .is_some()
    );
    assert!(
        sessions::by_token_hash(db, b"b")
            .await
            .unwrap()
            .unwrap()
            .revoked_at
            .is_none()
    );
}

#[tokio::test]
async fn agents_are_visible_to_their_owner_only() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    human(db, "bob").await;
    agent(db, "bot", "alice").await;

    assert!(agents::get(db, "alice", "bot").await.unwrap().is_some());
    assert!(agents::get(db, "bob", "bot").await.unwrap().is_none());
    assert_eq!(agents::ids(db, "alice").await.unwrap(), ["bot"]);
    assert_eq!(agents::count(db, "bob").await.unwrap(), 0);
    let p = users::principal(db, "bot").await.unwrap().unwrap();
    assert!(p.is_agent() && p.owner_id.as_deref() == Some("alice"));

    agents::insert_credential(db, "c1", "bot", b"secret-hash", NOW)
        .await
        .unwrap();
    let c = agents::credential_login(db, "c1").await.unwrap().unwrap();
    assert_eq!(c.agent_id, "bot");
    assert_eq!(c.owner_disabled, Some(false));
    assert!(!c.agent_disabled && c.revoked_at.is_none());
    assert_eq!(
        agents::revoke_credential(db, "c1", "other", NOW)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        agents::revoke_credential(db, "c1", "bot", NOW)
            .await
            .unwrap(),
        1
    );
    assert!(
        agents::credential_login(db, "c1")
            .await
            .unwrap()
            .unwrap()
            .revoked_at
            .is_some()
    );

    // Someone else can't delete the agent; its owner can, and its
    // credentials go with it.
    agents::delete(db, "bot", "bob").await.unwrap();
    assert!(users::exists(db, "bot").await.unwrap());
    agents::delete(db, "bot", "alice").await.unwrap();
    assert!(!users::exists(db, "bot").await.unwrap());
    assert!(agents::credential_login(db, "c1").await.unwrap().is_none());
}

#[tokio::test]
async fn directory_search_respects_its_mode() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    human(db, "albert").await;
    agent(db, "al-bot", "alice").await;
    agent(db, "al-other", "albert").await;
    users::set_disabled(db, "albert", true).await.unwrap();

    // Disabled people and other people's agents never show up.
    assert_eq!(
        users::search(db, "alice", "al", "al%").await.unwrap(),
        ["al-bot"]
    );
    human(db, "alfred").await;
    assert_eq!(
        users::search(db, "alice", "al", "al%").await.unwrap(),
        ["al-bot", "alfred"]
    );
    assert_eq!(
        users::find(db, "ALFRED@example.org").await.unwrap(),
        ["alfred"]
    );

    // The private directory: only people one shares a vault or a note with
    // (one's agents too), by name or exact address.
    let found = |q: &'static str, like: &'static str| async move {
        users::search_known(db, "alice", q, like).await.unwrap()
    };
    let known = |q: &'static str, like: &'static str| async move {
        found(q, like)
            .await
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>()
    };
    assert_eq!(known("al", "al%").await, ["al-bot"]);
    assert!(known("alfred@example.org", "x%").await.is_empty());
    human(db, "alma").await;
    human(db, "alvin").await;
    vault(db, "v", "alma", &[("alice", Role::Viewer)]).await;
    assert_eq!(known("al", "al%").await, ["al-bot", "alma"]);
    assert_eq!(known("alma@example.org", "x%").await, ["alma"]);
    // A note of alice's vault shared with alfred; one of alvin's shared
    // with alice: either way they know each other — alfred as anyone she
    // shares with, alvin (whose note she was given) by name only, without
    // his address.
    vault(db, "w", "alice", &[]).await;
    share(db, "w", "n", "alfred", Role::Viewer).await;
    human(db, "alex").await;
    vault(db, "x", "alvin", &[("alex", Role::Editor)]).await;
    share(db, "x", "m", "alice", Role::Editor).await;
    assert_eq!(
        found("al", "al%").await,
        [
            ("al-bot".to_string(), false),
            ("alfred".to_string(), true),
            ("alma".to_string(), true),
            ("alvin".to_string(), false),
        ]
    );
    assert_eq!(known("alfred@example.org", "x%").await, ["alfred"]);
    assert!(known("alvin@example.org", "x%").await.is_empty());
    // The other members of a vault a note is shared from: no (alex).
    // Someone with whom only a third person shares: no (alba).
    human(db, "alba").await;
    vault(db, "y", "alma", &[("alba", Role::Editor)]).await;
    let names = known("al", "al%").await;
    assert!(!names.contains(&"alex".to_string()));
    assert!(!names.contains(&"alba".to_string()));
}

#[tokio::test]
async fn audit_entries_by_vault_and_user() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;
    audit::record(
        db,
        Some("alice"),
        None,
        Some("v"),
        "vault.create",
        None,
        serde_json::json!({}),
    )
    .await;
    audit::record(
        db,
        Some("alice"),
        Some("alice"),
        None,
        "login",
        None,
        serde_json::json!({ "x": 1 }),
    )
    .await;
    let v = audit::for_vault(db, "v").await.unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].action, "vault.create");
    assert_eq!(v[0].actor_name.as_deref(), Some("alice"));
    let u = audit::for_user(db, "alice").await.unwrap();
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].details, serde_json::json!({ "x": 1 }));
}

#[tokio::test]
async fn single_use_login_records() {
    let t = test_db().await;
    let db = &t.db;
    human(db, "alice").await;

    sessions::insert_login_code(db, b"code", "alice", NOW, None)
        .await
        .unwrap();
    assert_eq!(
        sessions::take_login_code(db, b"code").await.unwrap(),
        Some(("alice".to_string(), NOW, None))
    );
    assert_eq!(sessions::take_login_code(db, b"code").await.unwrap(), None);
    // An app's code keeps its PKCE challenge.
    sessions::insert_login_code(db, b"app", "alice", NOW, Some("challenge"))
        .await
        .unwrap();
    assert_eq!(
        sessions::take_login_code(db, b"app").await.unwrap(),
        Some(("alice".to_string(), NOW, Some("challenge".to_string())))
    );

    let st = sessions::OidcState {
        pkce_verifier: "v".into(),
        nonce: "n".into(),
        return_to: "/".into(),
        expires_at: NOW,
        browser_hash: Some(vec![1]),
        app_redirect: Some("http://127.0.0.1:4321/callback".into()),
        code_challenge: Some("challenge".into()),
    };
    sessions::insert_oidc_state(db, "state", &st).await.unwrap();
    let got = sessions::take_oidc_state(db, "state")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.browser_hash, Some(vec![1]));
    assert_eq!(
        got.app_redirect.as_deref(),
        Some("http://127.0.0.1:4321/callback")
    );
    assert_eq!(got.code_challenge.as_deref(), Some("challenge"));
    assert!(
        sessions::take_oidc_state(db, "state")
            .await
            .unwrap()
            .is_none()
    );

    let ip = "203.0.113.7";
    assert!(
        sessions::insert_device_grant(db, b"dc", "ABCD-EFGH", "cli", ip, NOW, NOW + 100)
            .await
            .unwrap()
    );
    assert!(
        !sessions::insert_device_grant(db, b"dc2", "ABCD-EFGH", "cli", ip, NOW, NOW + 100)
            .await
            .unwrap()
    );
    assert!(
        sessions::pending_device_grant(db, "ABCD-EFGH", NOW + 100)
            .await
            .unwrap()
            .is_none()
    );
    let pending = sessions::pending_device_grant(db, "ABCD-EFGH", NOW)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.3.as_deref(), Some(ip));
    assert_eq!(
        sessions::decide_device_grant(db, "ABCD-EFGH", true, "alice", NOW)
            .await
            .unwrap(),
        1
    );
    // The address is forgotten once decided, and once expired.
    let kept = |code: &'static [u8]| {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT requested_from FROM device_grants WHERE device_code_hash = ?",
        )
        .bind(code)
        .fetch_one(db)
    };
    assert_eq!(kept(b"dc").await.unwrap(), None);
    assert!(
        sessions::insert_device_grant(db, b"dc3", "WXYZ-WXYZ", "cli", ip, NOW, NOW + 100)
            .await
            .unwrap()
    );
    sessions::forget_device_grant_addresses(db, NOW + 99)
        .await
        .unwrap();
    assert_eq!(kept(b"dc3").await.unwrap().as_deref(), Some(ip));
    sessions::forget_device_grant_addresses(db, NOW + 100)
        .await
        .unwrap();
    assert_eq!(kept(b"dc3").await.unwrap(), None);
    // Decided once only.
    assert_eq!(
        sessions::decide_device_grant(db, "ABCD-EFGH", false, "alice", NOW)
            .await
            .unwrap(),
        0
    );
    let g = sessions::device_grant(db, b"dc").await.unwrap().unwrap();
    assert_eq!(
        (g.status.as_str(), g.user_id.as_deref()),
        ("approved", Some("alice"))
    );
}
