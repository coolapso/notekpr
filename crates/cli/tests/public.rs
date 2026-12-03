//! Public links (docs/protocol.md §5.7) from the CLI: `publish` makes one
//! and puts up the first copy, the sync daemon of whoever made it keeps the
//! copy current — whoever changes the note —, and `unpublish` ends it.

use crate::common::*;
use clap::Parser;
use notekpr_cli::cli::Cli;
use notekpr_cli::{commands, manage, ops, public};
use notekpr_core::protocol::{PublicCopyResponse, Role};
use notekpr_core::public::{PublicNote, Reader, parse_address};

/// Run a command line for the test client `who`, as `notekpr` does.
async fn run(srv: &TestServer, who: &str, args: &[&str]) {
    let mut argv = vec!["notekpr", "-q", "--profile", who];
    argv.extend_from_slice(args);
    commands::run_in(Cli::try_parse_from(argv).unwrap(), srv.dirs(who))
        .await
        .unwrap();
}

/// What anyone with the link reads: no account, no token.
async fn read(srv: &TestServer, address: &str) -> Option<(Reader, PublicNote)> {
    let (id, fragment) = parse_address(address)?;
    let reader = Reader::new(&id, &fragment?).ok()?;
    let resp = reqwest::get(format!("{}/api/v1/public/{id}", srv.url))
        .await
        .ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let got: PublicCopyResponse = resp.json().await.ok()?;
    let note = reader
        .open_copy(&got.verify_key, &got.copy, &got.signature)
        .ok()?;
    Some((reader, note))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_note_published_from_the_cli_follows_its_changes() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    manage::create_vault(&alice, "Garden").await.unwrap();
    let ah = hub(&alice).await;
    ops::put_attachment(
        &ah,
        "Garden",
        "attachments/beds.png",
        b"a picture",
        Some("image/png"),
    )
    .await
    .unwrap();
    ops::put_document(
        &ah,
        "Garden",
        "Plans/Spring.md",
        "# Spring\n\n![[beds.png]] See [[Secret/Budget]].\n",
        None,
    )
    .await
    .unwrap();
    let v = ah.resolve("Garden").await.unwrap();
    let vid = v.lock().await.id().to_string();
    ah.sync_vault(&vid).await.unwrap();

    let address = public::publish(&ah, &v, "Plans/Spring").await.unwrap();
    assert!(address.starts_with(&srv.url), "{address}");
    // Again: the same link.
    assert_eq!(
        public::publish(&ah, &v, "Plans/Spring").await.unwrap(),
        address
    );
    let (reader, copy) = read(&srv, &address).await.expect("the first copy");
    assert_eq!(copy.title, "Spring");
    assert!(copy.text.contains("See Budget."), "{}", copy.text);
    assert!(!copy.text.contains("Secret"), "{}", copy.text);
    let (fid, f) = copy.files.iter().next().expect("the picture goes along");
    assert_eq!(f.name, "beds.png");
    let ct = reqwest::get(format!(
        "{}/api/v1/public/{}/files/{fid}",
        srv.url, reader.id
    ))
    .await
    .unwrap()
    .bytes()
    .await
    .unwrap();
    assert_eq!(reader.open_file(fid, &ct).unwrap(), b"a picture");

    // Alice's sync daemon keeps it current, also when Bob (an editor of the
    // vault) changes it.
    let live_alice = live(ah.clone()).await;
    let bob = login(&srv, "bob").await;
    share(&alice, &v, "bob", Role::Editor, false).await.unwrap();
    let bh = hub(&bob).await;
    ops::put_document(
        &bh,
        "Garden",
        "Plans/Spring.md",
        "# Spring\n\nTulips first.\n",
        None,
    )
    .await
    .unwrap();
    bh.sync_vault(&vid).await.unwrap();
    eventually(20, "Bob's change on the public page", || async {
        read(&srv, &address)
            .await
            .is_some_and(|(_, n)| n.text.contains("Tulips first."))
    })
    .await;
    let (_, now) = read(&srv, &address).await.unwrap();
    assert!(now.files.is_empty(), "the picture it no longer shows went");

    // In the trash: the page says the note is gone.
    ops::delete_document(&bh, "Garden", "Plans/Spring.md")
        .await
        .unwrap();
    bh.sync_vault(&vid).await.unwrap();
    eventually(20, "the page saying the note is gone", || async {
        read(&srv, &address).await.is_some_and(|(_, n)| n.gone)
    })
    .await;

    // Bob isn't an owner: he can't turn it off. Alice can.
    let bv = bh.resolve("Garden").await.unwrap();
    assert!(public::unpublish(&bh, &bv, "Plans/Spring").await.is_err());
    live_alice.stop().await;
    let listed = public::list(&ah, &v).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].address.as_deref(), Some(address.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_one_shot_command_updates_the_page_before_it_ends() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    manage::create_vault(&alice, "Notes").await.unwrap();
    let ah = hub(&alice).await;
    ops::put_document(&ah, "Notes", "Plan.md", "first\n", None)
        .await
        .unwrap();
    let v = ah.resolve("Notes").await.unwrap();
    let vid = v.lock().await.id().to_string();
    ah.sync_vault(&vid).await.unwrap();
    let address = public::publish(&ah, &v, "Plan").await.unwrap();
    drop(ah);

    // `notekpr mv`, as a command (no daemon running): the page has the
    // new name before the command ends.
    run(
        &srv,
        "alice",
        &["mv", "Notes", "Plan.md", "Archive/Done.md"],
    )
    .await;
    let (_, copy) = read(&srv, &address).await.unwrap();
    assert_eq!(copy.title, "Done");
    assert_eq!(copy.text, "first\n");

    run(&srv, "alice", &["unpublish", "Notes", "Archive/Done"]).await;
    assert!(read(&srv, &address).await.is_none());
    // Made again: a new link.
    let ah = hub(&alice).await;
    let v = ah.resolve("Notes").await.unwrap();
    let again = public::publish(&ah, &v, "Archive/Done").await.unwrap();
    assert_ne!(again, address);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_turned_off_is_never_used_again_whatever_the_server_says() {
    let srv = start().await;
    let alice = login(&srv, "alice").await;
    manage::create_vault(&alice, "Notes").await.unwrap();
    let ah = hub(&alice).await;
    ops::put_document(&ah, "Notes", "Plan.md", "first\n", None)
        .await
        .unwrap();
    let v = ah.resolve("Notes").await.unwrap();
    let vid = v.lock().await.id().to_string();
    ah.sync_vault(&vid).await.unwrap();
    let address = public::publish(&ah, &v, "Plan").await.unwrap();
    let (id, _) = parse_address(&address).unwrap();
    type Row = (String, String, Vec<u8>, Vec<u8>, String, i64);
    let row: Row = sqlx::query_as(
        "SELECT vault_id, object_id, verify_key, key_envelope, created_by, created_at
         FROM public_links WHERE id = ?",
    )
    .bind(&id)
    .fetch_one(&srv.state.db)
    .await
    .unwrap();
    public::unpublish(&ah, &v, "Plan").await.unwrap();
    drop((ah, v));

    // A malicious server brings it back as it was, and the note changes.
    sqlx::query(
        "INSERT INTO public_links (id, vault_id, object_id, verify_key, key_envelope, created_by, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&row.0)
    .bind(&row.1)
    .bind(&row.2)
    .bind(&row.3)
    .bind(&row.4)
    .bind(row.5)
    .execute(&srv.state.db)
    .await
    .unwrap();
    let copy = || async {
        sqlx::query_scalar::<_, Option<Vec<u8>>>("SELECT copy FROM public_links WHERE id = ?")
            .bind(&id)
            .fetch_one(&srv.state.db)
            .await
            .unwrap()
    };
    let ah = hub(&alice).await;
    ops::put_document(
        &ah,
        "Notes",
        "Plan.md",
        "second, not for the public\n",
        None,
    )
    .await
    .unwrap();
    ah.sync_vault(&vid).await.unwrap();
    ah.public.settle(&ah, &vid).await.unwrap();
    assert!(
        copy().await.is_none(),
        "nothing put up under a link turned off"
    );
    drop(ah);

    // Nor when the settings saying so can't be read: none is used then.
    let url = proxy(
        &srv.url,
        std::sync::Arc::new(|_, path| path.ends_with("/me/prefs").then_some(Fault::Reply(500))),
    )
    .await;
    let store = notekpr_cli::profile::ProfileStore::new(&srv.dirs("alice"), "alice").unwrap();
    store.update(|p| p.server = url.clone()).unwrap();
    let through = reopen(&srv, "alice", "alice").await;
    let th = hub(&through).await;
    assert!(th.public.settle(&th, &vid).await.is_err());
    assert!(copy().await.is_none());
}
