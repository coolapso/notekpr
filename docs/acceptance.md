# Acceptance criteria and the tests that prove them

What notekpr must do, requirement by requirement, and which tests prove
each. Criteria 1–18 are those the first release had to meet; the others
came with the features they cover. Each criterion's tests are listed under
it, by the suite they are in:

- **S** = `cargo test -p notekpr-server` (`crates/server/tests/`)
- **C** = `cargo test -p notekpr-core`
- **E** = browser suite `tests/e2e/run.sh` (the tests in
  `tests/e2e/suite_*.py`, by topic)
- **L** = CLI tests `cargo test -p notekpr-cli` (`crates/cli/tests`)
- **X** = browser ↔ CLI test `tests/e2e/cross_client.py`
- **R** = drawings' formats and editor `cargo test -p notekpr-draw` (unit
  tests; `tests/editor.rs`)
- **W** = drawings in the browser, read back with the CLI
  `tests/e2e/drawings.py`
- **D** = the desktop app `tests/e2e/desktop.py`

## 1. Two independently authenticated users can create private vaults

Verified by:

- **S** `private_vaults_are_isolated_and_sharing_works`
- **E** `test_collab` (two browsers)

## 2. Neither user can access the other's private content

Verified by:

- **S** same test: list/get/keys/changes/push on another user's vault all return
  404

## 3. One user can share a vault with the other

Verified by:

- **S** `private_vaults_are_isolated_and_sharing_works`
- **E** `test_collab` (Share dialog)

## Sharing by invitation

Every share with a person is an invitation (by address, or by account for
someone one shares with): the answer is the same whether an address has an
account; the person accepts (signed with their key) or declines (the owners
aren't told: it looks unanswered); only then does an owner's app add them,
checking the invitation is signed by an owner the log shows, at most 90 days
old, accepted by whom it named with the key it wraps to (and pinned, if one
was); invitations end when done, cancelled, expired or their inviter stops being
an owner, and their addresses are forgotten; limits per person (waiting, per
day); the apps suggest only people one shares with (or everyone, with the
`search` directory); one's own agents join without.

Verified by:

- **C** `an_accepted_invitation_from_an_owner_is_added`,
  `no_server_makes_or_accepts_one`, `an_owner_who_stepped_down_invites_no_one`,
  `addresses_are_kept_lowercased_and_checked`
- `crates/sync`
  `an_owners_app_adds_whoever_accepted_with_the_vault_key_and_a_log_entry`,
  `a_note_goes_with_its_own_key_signed_for_them`
- **S** `sharing_is_by_invitation`,
  `notes_are_shared_by_invitation_and_owners_invitations_end_with_them`,
  (`admin.rs`) `sizes_rates_and_sign_ins_change_without_a_restart` (the
  directory), `directory_search_respects_its_mode` (repo)
- **L** `strangers_are_invited_by_address_and_join_once_they_accept`,
  `sharing_needs_an_exact_name_not_a_prefix`
- **E** `test_invitations` (by address, declined, cancelled, accepted while the
  owner is away, suggestions), `test_note_sharing` (a note's invitation never
  names it)
- **X** `cross_client` (the CLI accepts a browser's invitation)

## Public notes

An owner makes a note readable by anyone with its link, without an account; the
server stores only a copy it can't read (the key is in the link's `#` part),
signed with the link's own key, whose id the link carries; only the apps of the
owner who made the link hold its keys and put up copies — whoever changed the
note —, with internal links rewritten (no folder or other note's name) and files
named by their hash; no files for a note ever shared on its own with an editor;
not both a public note and an outside editor; any owner turns a link off (also
while read-only), and it ends with its note, its vault or its maker's ownership,
never to be made again; administrators turn public notes off and take a reported
link down by its id; recipients of the note never hear it is public.

Verified by:

- **C** `public::tests` (keys sealed for their maker only, copies only the
  link's keys make, files checked against their ids, links rewritten, reference
  definitions and HTML, no files after an outside editor)
- **S** (`public.rs`) `a_public_note_is_read_without_an_account`,
  `only_its_maker_puts_up_copies_and_only_signed_ones`,
  `what_cannot_be_made_public`,
  `a_public_note_and_an_outside_editor_exclude_each_other`,
  `links_end_with_their_note_and_their_makers_ownership`,
  `administrators_take_links_down_and_turn_public_notes_off`,
  `a_link_is_turned_off_while_the_server_is_read_only`,
  `people_a_note_is_shared_with_never_hear_it_is_public`,
  `a_public_page_is_not_for_search_engines`
- **L** (`public.rs`) `a_note_published_from_the_cli_follows_its_changes`,
  `a_one_shot_command_updates_the_page_before_it_ends`
- **E** `test_public_notes` (a browser not signed in reads it with its picture,
  it follows the note, without its key or turned off nothing)

## 4. Both can collaboratively edit shared notes

Verified by:

- **S** concurrent edits merge
- **E** `test_collab` both editors converge, presence and cursors shown

## 5. Changes synchronize across connected clients

Verified by:

- **S** `websocket_live_sync_acks_and_presence`
- **E** `test_collab`
- **L** `shared_vault_reaches_running_sync_live`
- **X** browser ↔ CLI mirror both ways

## 6. Clients can edit offline and synchronize later

Verified by:

- **E** `test_features` (server stopped, edits queued, restart, viewer receives
  them)
- **L** `offline_edits_reconcile_and_pending_queue_survives_restart`

## 7. No edits silently lost during concurrent editing or reconnection

Verified by:

- **C** `note_concurrent_edits_merge`
- **S** `pushes_are_idempotent_and_snapshots_compact` (idempotent retries)
- **E** offline test
- **L** `mirror_syncs_both_ways_and_merges_external_edits` (stale
  external-editor save preserves both edits),
  `concurrent_offline_creation_gives_two_files_not_a_lost_note`
- **E** `test_recovered_copy`
- **C** `unsent_edits_of_a_note_deleted_elsewhere_are_kept`,
  `unsent_edits_refused_because_their_note_is_gone_are_kept` (unsent edits of a
  note someone deletes for good meanwhile are kept as a "(recovered)" copy —
  whether the deletion arrives live, with the catch-up after reconnecting, or as
  a refused upload)

## 8. The server cannot decrypt note contents

Verified by:

- Architecture: the server holds no vault key (see security.md).
- **S** checks stored payloads and vault metadata contain no plaintext.
- Nor can it add members, plant vault keys or slip in content: **L**
  `a_member_the_owner_never_added_gets_no_keys`,
  `a_vault_key_the_owner_never_made_is_refused`,
  `an_open_vault_never_takes_a_key_the_owner_never_made`,
  `a_rolled_back_membership_log_is_noticed`,
  `a_new_device_knows_the_vault_had_a_log`,
  `content_a_server_slips_in_is_refused`,
  `a_new_vault_is_signed_from_its_start`,
  `a_note_recipient_the_owner_never_added_gets_no_key`,
  `a_note_key_counts_only_from_an_owner_the_log_shows`,
  `a_note_key_from_an_owner_since_demoted_is_signed_again`,
  `an_older_settings_copy_is_never_saved_again_without_whom_we_trust`,
  `a_recovery_checks_what_the_apps_check` (an export is checked as the apps
  check: forged keys and content left out, what can't be checked marked
  unchecked)
- **S** `membership_changes_carry_owner_signed_log_entries`,
  `signed_content_is_required_once_the_log_says_so`,
  `a_new_vault_requires_signed_changes_from_its_start`
- **E** `test_collab` (signed log and changes), `test_membership_log_withheld`,
  `test_new_vault_signed_from_its_start`, `test_note_recipient_never_added`,
  `test_note_key_without_owner_proof`

## 9. Document bodies, attachments and sensitive filenames encrypted before upload

Verified by:

- Paths/names live in the encrypted index object
- **S** asserts ciphertext only
- attachments test decrypts client-side

## 10. A revoked collaborator cannot access future content after key rotation

Verified by:

- **S** `viewers_are_read_only_and_revocation_rotates_keys`: removed member gets
  404 and their old keys cannot decrypt epoch-2 content
- **S** `removing_someone_renews_the_key_in_the_same_request` (no removal
  without the new key; a refused key leaves everything as it was),
  `a_signed_removal_carries_the_new_keys_entry`,
  `keys_someone_who_left_still_knows_are_marked_for_rotation` (leaving, a note
  removed from someone's list, a shared note deleted for good and brought back),
  `agents_are_scoped_to_shared_vaults` (deleting an agent marks its keys)
- **L** `revocation_rotates_keys_and_keeps_local_copy_read_only`,
  `removing_a_member_renews_every_notes_key` (every note's own key moves on in
  the same rotation),
  `keys_someone_who_left_knows_are_renewed_by_the_owners_sync`
- `crates/sync` `a_removal_and_the_new_key_are_signed_one_after_the_other`

## 11. Device enrollment and recovery work without server-held plaintext keys

Verified by:

- **S** `device_enrollment_and_recovery`
- **E** `test_devices_and_recovery` (code comparison, approval, recovery-key
  unlock)

## Post-quantum keys

Apps from before upgrade by themselves once the server takes them (the account's
keys, each device's, everyone's own boxes sealed again; a retry sends the key
already saved; an app running while its server is updated, or whose upgrade was
refused, tries again as it reconnects or as the server accepts changes again);
keys handed to people and devices can be sealed with the hybrid ML-KEM-1024 +
P-384 KEM (version 2 boxes, beside X25519's, which keep opening), to someone's
KEM key only once it checks out with their pinned account key; their keys
pinned, other keys or none later refused like a changed key (nothing sealed to
them, not even with X25519); a server that stops taking them refused; an
account's KEM and ML-DSA-87 keys are derived from its secret (fixed for good),
published once with signatures by both its keys, and seen only where its account
key is (a vault's members' together, never by someone a single note is shared
with); a device's own KEM key is approved with it and covered by its
verification code; a device upgrades itself only, the same key twice taken;
everyone replaces only their own boxes, never adding one, grant signatures kept;
what's replaced or deleted is gone from the database's files; administrators see
who hasn't upgraded; apps older than the release that brought them (1.2.0) were
told to update.

Verified by:

- **C** `crypto::tests` (`kem_boxes`, `ml_dsa_signatures`, `fixed_vectors`: a
  stored box and signature, derived public keys), `keys::tests`
  (`account_pq_keys`, `device_kem_keys`, `derived_key_vectors`), `engine::tests`
  (`keys_are_sealed_to_kem_keys_where_known`,
  `devices_with_kem_keys_are_approved_with_them`,
  `new_accounts_start_with_their_keys_when_the_server_takes_them`,
  `ones_own_boxes_are_sealed_again`)
- `crates/sync` `pq_keys::keys_are_pinned_then_held_to`,
  `keys_are_sealed_to_whom_they_check_out_for`,
  `a_server_that_stops_listing_the_suite_is_refused`, (properties)
  `pinned_post_quantum_keys_hold`
- **S** (`pq_keys.rs`) `an_account_publishes_its_keys_once`,
  `keys_are_seen_where_the_account_key_is`,
  `owners_see_the_keys_of_whoever_accepted`,
  `members_replace_only_their_own_boxes`,
  `a_note_s_recipient_replaces_their_boxes_and_keeps_the_grant`,
  `a_device_upgrades_itself_once`,
  `a_new_device_with_a_kem_key_is_approved_with_it`,
  `a_new_account_starts_with_its_keys`, `administrators_see_who_has_upgraded`,
  `rotations_may_be_larger_than_other_requests`,
  `the_new_routes_wait_while_the_server_is_read_only`,
  `replaced_boxes_are_gone_from_the_files`, `deleted_boxes_are_overwritten`,
  `replaced_boxes_leave_the_files_by_themselves`,
  `a_long_reader_holds_up_no_writes`
- **L** (`pq_keys.rs`) `an_account_from_before_upgrades_once` (the account's
  keys, the device's, its own boxes, the export),
  `an_interrupted_upgrade_sends_the_key_it_saved`,
  `keys_go_to_kem_keys_and_pinned_ones_hold` (a server hiding someone's keys:
  left out, not sealed to with X25519),
  `a_folder_leaves_the_windows_device_alone`,
  `pins_are_shared_and_made_only_against_checked_keys`,
  `a_device_without_a_kem_key_isnt_approved_once_they_are_used`,
  `a_retried_agent_setup_keeps_its_post_quantum_keys`,
  `a_refused_upgrade_is_tried_again` (the sync daemon, after read-only: the
  account, its own boxes), `a_vault_left_doesnt_hold_the_upgrade_up`,
  (`agent.rs`) `agent_gateway_is_scoped_audited_and_syncs` (its keys from the
  start), (`adopt.rs`) `a_hand_over_that_doesnt_add_up_is_refused` (keys that
  aren't the device's), (`recover.rs`)
  `an_export_with_keys_sealed_to_kem_keys_recovers`
- **S** (`admin.rs`) `apps_older_than_the_server_accepts_are_told_to_update`
- **E** `test_post_quantum_upgrade` (a page open while its server starts taking
  them upgrades as it reconnects; an account and device from before upgrade when
  the app opens, two tabs at once: the device's KEM key once, its seed kept, the
  account's keys, its own boxes sealed again, everything still opens; a device
  approved after has a KEM key, and one recovered too, whatever the server hid
  when it asked for approval; synced settings the server won't hand over stop
  recovery), `test_note_sharing` (a vault's new key renews a shared note's,
  sealed to its recipient's KEM key)

## Post-quantum signatures (who gets a key)

The membership log carries people's post-quantum keys (in the entries that add
or share with them, or written down by an owner's app with `pq_keys`, its own
first); from the entry that gives a signer's keys on, what they sign there needs
both an Ed25519 and an ML-DSA-87 signature over the same statement, and a second
half from someone without keys in the log is refused; keys never change nor go;
an owner with keys makes owners only of members with keys (the apps write theirs
down first, or say why not); a log from before verifies byte for byte as it did;
owner proofs carry the owners' keys (a vault made with keys can't be shown
without them); the server runs the same rules before storing an entry, and takes
keys in one only as it has them; apps check every key pair a log or proof ever
gave against their pins, pin the new, and re-pin someone's keys when accepting
their changed account key; keys are sealed to the keys the log has, which the
server must show too; an invitation is completed only with the person's keys,
sealed to those; nothing is signed into a log with keys for a server that
doesn't take hybrid signatures, and one that stops listing them is refused; a
draining older server's proof is waited for, not alarmed at; exports with keys
in their logs are format 3, and a recovery checks them against the pins;
note-key grants are signed with both halves and need both where the owner proof
gives the owner's keys, those lacking the second half signed again before an
owner's keys go into the log; invitations and their acceptances carry both
halves, needed by an owner's app wherever the log gives the signer's keys, and
those made before get the second half from their maker's own app only; device
approvals and recovery-key rotations carry it once the server has the account's
keys, and the server checks any that comes; apps older than the release that
brought them (1.3.0) are told to update.

Verified by:

- **C** `memberlog::tests`
  (`note_grants_need_both_halves_where_the_owners_keys_are_known`,
  `a_log_from_before_post_quantum_keys_verifies_byte_for_byte`,
  `hybrid_signatures_need_both_halves_where_the_key_is_known`,
  `a_vault_made_with_post_quantum_keys_signs_with_both_halves`,
  `a_second_half_without_keys_in_the_log_is_refused`,
  `pq_keys_bring_a_vault_from_before_over`,
  `keys_never_change_and_owners_keep_them`,
  `someone_a_note_was_shared_with_keeps_their_keys_as_a_member`,
  `an_owner_proof_carries_the_owners_keys`,
  `post_quantum_keys_in_a_log_are_checked_against_pins`),
  `invitation::tests::with_post_quantum_keys_both_halves_are_needed`,
  `engine::tests::device_approvals_and_recovery_updates_carry_both_halves`
- `crates/sync` `pq_keys::sealing_follows_the_log`,
  `a_batch_of_grants_fits_a_request`, `owners_keys_are_told_apart`,
  `invitations::an_invitation_with_both_halves_is_completed_with_the_persons_keys`,
  `an_owner_writes_down_everyones_keys_its_own_first`,
  `an_entry_after_our_own_keys_is_signed_with_both_halves`,
  `a_server_that_stops_listing_hybrid_signatures_is_refused`,
  `invitations::whoever_the_log_has_keys_for_is_added_only_with_those`,
  `a_log_with_keys_gets_nothing_for_a_server_without_hybrid_signatures`
- **S** (`pq_signatures.rs`) `the_server_says_it_takes_hybrid_signatures`,
  `once_the_log_has_an_owners_keys_ed25519_alone_is_refused` (and one put
  straight into the database refused by the apps),
  `a_vault_starts_its_log_with_its_creators_keys`,
  `an_export_with_keys_in_its_logs_is_checked_against_pins`,
  `grants_keep_their_second_half`, `invitations_carry_their_second_halves`,
  `device_approvals_and_recovery_updates_carry_their_second_half`, (`admin.rs`)
  `apps_older_than_the_server_accepts_are_told_to_update`
- **L** (`pq_signatures.rs`)
  `a_new_vault_starts_with_keys_and_people_join_with_theirs`,
  `a_log_giving_other_keys_than_pinned_is_refused`,
  `a_member_without_keys_is_made_an_owner_only_once_they_have_them`,
  `a_replaced_pin_reaches_the_synced_settings`,
  `a_shared_notes_proof_with_other_keys_than_pinned_is_refused`,
  `only_invitations_from_before_get_their_second_half`,
  `devices_and_recovery_keys_are_signed_with_both_halves`, (`member_log.rs`)
  `an_older_vault_gets_a_signed_checkpoint` (its owner's keys, then the others')
- **E** `test_post_quantum_signatures` (an account whose app first sees a server
  without them makes and shares a vault as before; once it sees them, its own
  keys then its member's are written down and everything after has both halves;
  a new member joins with theirs; a new vault starts with them; a server that
  stops listing them is refused)

## 12. The web frontend can edit encrypted vaults

Verified by:

- **E** all tests

## 13. An authorized desktop client can read and edit Markdown locally

Verified by:

- **L** `mirror_syncs_both_ways_and_merges_external_edits`,
  `a_handed_over_device_syncs_as_the_same_device`
- **X** files edited on disk reach the browser and vice versa
- **D** the desktop app's Markdown folder both ways, after starting again,
  signing out and in, forgetting the computer

## Desktop app sign-in

Apps sign in through the system browser and come back over loopback: the code
goes only to an IP-literal loopback address, only in the browser that started
it, only once the person confirmed the code the app shows, and is swapped only
with its PKCE verifier; the desktop app's page may call the API from its own
origins, no other.

Verified by:

- **S** (`oidc.rs`) `apps_sign_in_through_the_browser_and_get_back`,
  `an_apps_sign_in_waits_for_the_person_to_confirm_its_code`,
  `an_apps_address_must_be_its_own_loopback`,
  `a_providers_error_goes_back_to_the_app_that_asked`,
  `only_the_desktop_app_may_call_the_api_from_another_origin`
- **C** `app_sign_in_codes`
- `crates/desktop` `signin` tests (its listener: the right path, its own
  address; the code swapped for a session with its verifier)
- **D** signing in from the app's page, and through the system browser (the app
  opens the sign-in, shows the page's code, swaps what comes back for a session)
- **E** `test_app_sign_in` (the confirmation in a real browser, back to the app
  at 127.0.0.1 and [::1])

## Desktop app, only on this computer

The app runs the server inside itself with no sign-in from outside: only its own
code makes sessions; it answers only requests to its own 127.0.0.1 address and
port, and no web page; its data survives a new port, and the Markdown folder
follows it there; switching to a server and back keeps each one's notes.

Verified by:

- **S** (`embedded.rs`) `the_app_signs_itself_in_and_nothing_else_can`,
  `only_requests_to_its_own_address_and_not_from_web_pages`,
  `what_it_keeps_outlives_its_port`
- `crates/desktop` `local`, `folder`
  (`follows_the_app_s_own_server_to_its_new_port`) and `settings` tests
- **D** notes only on this computer: keys without a sign-in, what needs a
  server, the folder after a restart, to the server and back

## Desktop app, accounts

One account per server and on this computer, each with storage and a Markdown
folder of its own under a random id; switching (from the list) keeps each one's;
a folder runs only for its account's server; the 0.17 folder moves only to its
own account; removing hides; the CLI sees every account's folder.

Verified by:

- `crates/desktop` `settings` (`an_older_file_becomes_a_list_of_one`,
  `accounts_added_switched_and_removed`), `paths`, `folder`
  (`the_folder_from_before_accounts_goes_to_its_own_account_only`,
  `a_folder_runs_only_for_its_account_s_server`)
- **C** `every_desktop_account_s_folder_is_found`
- **D** accounts: one on the server, switching from the menu, the folder
  resuming, removing

## Desktop app, initial setup

Each account's setup shown once (accounts from before it too), the tray and
login asked once for the app; a folder with notes of its own brought in as
`notekpr setup` does (moved into a vault's folder there, or copied); the
Markdown folder the CLI keeps for the same person on the same server taken over:
its background sync stopped and turned off at login through systemd's user
manager (put back if nothing comes of it), the folder given back on the CLI's
side only while no CLI runs the profile, then taken by the app as any folder.

Verified by:

- `crates/desktop` `settings`
  (`each_account_is_set_up_once_and_the_app_asked_once`), `from_cli`
  (`only_the_person_s_own_folders_on_that_server`,
  `given_back_once_no_cli_runs_it`,
  `the_cli_s_background_sync_stopped_and_put_back`)
- **D** the setup left for later
- an Obsidian folder's notes moved in
- a running CLI's folder taken over through the setup, the CLI refused it from
  then on

## Desktop app, updates

Never updated by the app itself; a release newer than the app that its server
runs (or was built after) is told in the window until dismissed for that
release, in the tray and in its settings; development builds and notes only on
this computer say nothing; the server needing a newer app is told as an app to
install, not a page to reload.

Verified by:

- **C** `releases_newer_than_an_app`
- `crates/desktop` `update` (`what_to_tell`) and `settings` tests
- **D** a newer release: the bar, *How to update* opening the docs, dismissed
  and kept so after starting again

## Desktop app, notifications

Mentions shown as the system's notifications by the app, on Linux through the
desktop's notification service (the body escaped where it is markup), a click
bringing the window back and opening the thread; what the window hands the app
is text cut short and ids checked to be ids.

Verified by:

- `crates/desktop` `notify` (`shows_as_notekpr_and_a_click_runs_once`,
  `a_body_without_markup_goes_as_it_is`, `no_server_is_an_error`,
  `a_click_runs_once_and_only_the_last_are_kept`)
- **D** notifications turned on with no browser to allow them, a mention from a
  CLI user while the window isn't in front shown and its thread opened by the
  click, a script's ids refused

## Markdown folder, one keeper

A folder is kept in sync by one notekpr at a time — CLI profiles, the desktop
app's accounts, copies with settings of their own: a lock on the folder while a
sync runs, and `.notekpr-folder` naming its keeper (taken over only when its
keeper, known here, let it go, or when asked); never in or around another; a
planted marker (a link, another name for a file, a pipe) never written through;
`setup` takes it before changing anything; a sync finding another's folder
inside its own stops; given back by `sync --no-dir`, `logout --forget` and the
app's *Stop…*.

Verified by:

- **C** `folder_claim` tests
  (`one_keeper_at_a_time_and_while_it_keeps_the_folder`,
  `a_keeper_unknown_here_is_taken_over_only_when_asked`,
  `a_planted_marker_is_never_written_through`,
  `never_in_or_around_another_markdown_folder`,
  `given_back_only_by_its_keeper_and_not_while_it_runs`,
  `a_folder_replaced_while_kept_isn_t_the_one_held`)
- **L** `two_never_keep_one_folder`,
  `a_sync_never_reaches_into_another_s_folder` (`keepers.rs`)

## 14. An authorized agent client can read and update permitted documents without exposing plaintext to the server

Verified by:

- **S** `agents_are_scoped_to_shared_vaults`
- **L** `agent_gateway_is_scoped_audited_and_syncs`,
  `gateway_streams_change_events`
- agents can also use the CLI and a Markdown folder ([agents.md
  §3](agents.md#3-how-an-agent-works-with-notes))

## 15. Vaults can be exported in portable Markdown

Verified by:

- Web: vault settings → Export (zip of `.md` + attachments), Settings → Account
  → Data (the vaults chosen and the quick notes in one zip, imported elsewhere:
  E `test_export_import`)
- **L** `export_import_round_trip_preserves_paths_and_content`,
  `vaults_and_quick_notes_move_to_another_server` (to another server and
  deleting the old account),
  `without_the_server_a_device_exports_and_recovers_from_its_local_copies`
  (offline export and recover)

## 16. Encrypted backups can be restored successfully

Verified by:

- **S** `backup_and_restore_roundtrip` (online backup, restore into a new data
  dir, original keys decrypt notes and attachments)

## File store

Attachments in a file store (a folder by default, S3-compatible storage, or the
database): files named apart from each other, claimed by their rows, deleted a
grace period after them (deleted vaults too), uploads never claimed deleted
after an hour; attachments in the database moving out by themselves; a server
refused with a store missing its files, or with the database store while files
are elsewhere; several servers in one bucket under prefixes.

Verified by:

- **S** (`crates/server/tests/files.rs`)
  `attachments_are_files_in_the_store_and_rows_in_the_database`,
  `files_are_deleted_a_while_after_their_rows`,
  `uploads_never_claimed_are_deleted`,
  `attachments_in_the_database_move_to_the_file_store`,
  `backup_and_restore_roundtrip` (refused without the store's files)
- (`s3.rs`, `task test:s3`, Garage in Docker)
  `attachments_live_in_s3_compatible_storage`

## 17. Runs without proprietary cloud services or paid licenses

Verified by:

- Single self-hosted binary + SQLite
- any OIDC provider (verified with Dex)
- AGPL-3.0

## 18. A new family member can start without writing code or scripts

Verified by:

- **E** `test_onboarding`: sign in, one click to create keys, save recovery key,
  welcome note with instructions
- toolbar for formatting

## Sharing single notes

Selected notes can be shared without granting vault access; recipients get no
unrelated content, metadata, attachments or keys.

Verified by:

- **S** `individual_note_sharing` (every other vault endpoint → 404, only
  document-key payloads, no pre-share history, live single-note subscription,
  stale-key refusal, viewer/editor, revoke + key rotation, purge),
  `notes_have_own_keys_and_recipients_never_get_the_history_before_sharing` (a
  note's own private key, then a fresh unlinked one when sharing starts: no
  earlier payloads or chain links reach the recipient)
- **L** `single_note_sharing_end_to_end`,
  `a_new_note_is_never_under_the_vault_key_and_sharing_starts_a_fresh_key`,
  `an_older_note_moves_to_its_own_key_at_its_next_snapshot`,
  `a_note_key_the_owner_never_gave_is_refused`
- **S** `note_key_grants_carry_the_owners_signature`,
  `note_recipients_never_see_the_vaults_sequence_numbers` (positions in the
  note, not the vault's numbers: catch-ups, pushes, acks, snapshots without
  their signatures, live; nothing from before sharing),
  `note_positions_count_from_where_sharing_last_started`
- **E** `test_note_sharing` (share dialog, recipient view, live edits both ways,
  presence, rename, reload, revoke)

## Roles

Roles enforced by the server and shown in the client: owner, admin, editor,
viewer; editors move things to the trash, only the owner and admins delete for
good and read the activity log; admins are people, signed by the owner.

Verified by:

- **S** `only_the_owner_and_admins_delete_for_good`,
  `role_dependent_writes_follow_role_changes`,
  `viewers_are_read_only_and_revocation_rotates_keys`
- **C** `admins_are_signed_members_who_write_but_never_get_single_notes`
- **L** `only_the_owner_and_admins_empty_the_trash`
- **E** `test_vault_admins` (trash and settings for an editor, then live as an
  admin)

## Undoing a deletion for good

Emptying the trash (or *Delete forever*) can be undone by the vault's owner and
admins for `purge_undo_days` (default 30): gone for everyone at once (not
served, writes refused, shares end), listed under *Deleted for good* in the
trash (`trash list`), *Undo* (`trash undo`) puts it back in the trash and every
client gets its text and comments again; a note's own key keeps moving with
vault key rotations meanwhile; then the server erases it and the entry leaves
the index; `0` deletes at once.

Verified by:

- **S** `deleting_for_good_can_be_undone_for_a_while`,
  `without_an_undo_period_deleting_for_good_is_immediate`
- **C** `deleted_for_good_leaves_the_trash_until_undone`,
  `an_undone_deletion_brings_the_note_back_once_its_changes_are_fetched`,
  `deletions_and_undos_in_one_page_apply_in_order`
- **L** `deleting_for_good_can_be_undone`
- **E** `test_undo_purge`

## Signing in the command line

Device-code sign-in (RFC 8628) approved in the browser, which shows the client's
name and when and from which address the code was asked for (kept only while the
code is pending, never logged).

Verified by:

- **S** `device_authorization_grant_for_cli`, repo test
  `single_use_login_records` (the address forgotten once decided or expired)
- **E** `test_device_code`

## Quick notes (Personal storage)

Each person's own quick notes, in no vault — their Personal storage, which also
keeps their saved shapes: never shared (no members, agents, note shares or
comments), flat, at most `quick_notes_per_user` (or the person's own allowance)
notes, deleted for good; a note leaves by moving to a vault with its
attachments, the original going only once the server has the copy; one made
where there was no room stays on that device until there is; no vault may be
named "Quick notes", which always means them; files only for the notes linking
to them, an unlinked one going for good after an hour.

Verified by:

- **S** `quick_notes_are_one_per_person_and_never_shared`, (`admin.rs`)
  `quick_notes_hold_as_many_notes_as_allowed`,
  `quick_notes_are_once_per_person_and_count_their_notes` (repo)
- **C** `only_ones_own_quick_notes_count`,
  `no_vault_is_named_like_the_quick_notes`,
  `files_stay_only_while_a_note_links_to_them`
- `crates/sync` `a_new_quick_note_without_room_waits_with_its_key`,
  `updates_refused_for_full_quick_notes_wait_for_room`
- **L** `quick_notes_need_no_vault_and_stay_flat`,
  `quick_notes_move_to_a_vault_with_their_attachments`,
  `quick_notes_hold_as_many_as_allowed`,
  `quick_notes_keep_files_only_for_their_notes`,
  `quick_notes_are_a_flat_folder_that_deletes_for_good`,
  `quick_notes_folder_takes_files_only_for_their_notes` (the Markdown folder)
- **E** `test_quick_notes`

## Drawings per vault

Objects say once whether they are drawings (with their first key or the update
making them), never changed; each vault's drawings are counted, whoever draws
(the trash counts, deleted for good doesn't), against `drawings_per_vault`
(unlimited by default) or the vault's own allowance; a new one beyond it is
refused (key: `403 limit_reached`, push: `drawings_full`), kept on the device
and sent once there's room, and a new `.drawing` file in the Markdown folder
waits on disk; bringing one back needs room; moving a drawing into a vault
without room is refused before anything is copied; administrators set the
default and one vault's own, and its members' apps hear of it; the migration
keeps every row.

Verified by:

- **S** `objects_say_once_whether_they_are_drawings`,
  `new_drawings_wait_for_room_in_their_vault`, (`admin.rs`)
  `administrators_set_how_many_drawings_a_vault_may_hold`,
  `drawings_count_per_vault` (repo), `the_drawings_migration_keeps_everything`
  (`db.rs`)
- **C** `room_follows_the_limit`, `objects_are_notes_unless_said_otherwise`,
  `drawings_are_limited_per_vault`
- `crates/sync` `drawings_say_so_and_wait_for_room`
- **L** `a_drawing_moves_only_to_a_vault_with_room`,
  `a_new_drawing_waits_on_disk_while_its_vault_is_full`
- **W** the vault's Drawings page (its drawings from every folder, how many)

## Drawings look as in Excalidraw

rough.js, perfect-freehand and Excalidraw's shapes ported: the same drawing
gives the same SVG (but the embedded font), number for number.

Verified by:

- **R** `same_as_excalidraws_export` (`example.svg`, dark mode, byte for byte),
  `same_paths_as_excalidraw_svg_export`, `get_stroke_matches_snapshots`
  (perfect-freehand's own), the rough and `js` tests (V8's
  `sin`/`cos`/`atan2`/`hypot`, JavaScript's number printing)

## Drawing files

notekpr's own `.drawing` files (Excalidraw's JSON); Excalidraw's `.excalidraw`,
its clipboard and libraries, Obsidian's `.excalidraw.md` read and written (and
its drawings under other names, by their front matter); imports turn them into
drawings, embeds `![[X.excalidraw]]` (or `![[X]]`) find `X.drawing`; synced as
they are (a note, a file), they show as drawings, view-only (with the pictures
of the vault they link to), until made drawings when asked; the Markdown folder
merges edits element by element.

Verified by:

- **R** `round_trip_loses_nothing`, `clipboard_and_not_drawings`,
  `libraries_both_versions`, `reads_the_plugins_files`, `writes_what_it_reads`
  (lz-string byte for byte)
- **C** `other_apps_drawings_become_ours`
- **L** `importing_other_apps_drawings_makes_drawings`,
  `writing_a_drawing_file_makes_a_drawing`,
  `drawings_are_files_merged_element_by_element`,
  `export_import_round_trip_preserves_paths_and_content`,
  `drawings_are_listed_as_drawings`,
  `vaults_and_quick_notes_move_to_another_server` (the Drawings too)
- **R** `pictures_shown_from_the_vault_are_named`,
  `the_front_matter_tells_a_drawing`
- **W** the Export menu, an `.excalidraw` file made a drawing, Obsidian's and
  Excalidraw's files shown view-only (embedded, opened, on the Drawings page
  uncounted; Obsidian's renamed one by its front matter), one made a drawing
  when asked, its picture with it

## Editing drawings

Excalidraw's tools and shortcuts; selecting, moving, resizing, turning; labels
(an arrow's or a line's in a gap of its line — lines too, unlike Excalidraw);
arrows attached to shapes (dragged ends too, inside when held); a line's points;
elbow arrows; grid and snapping; frames; sticky notes; pictures; links; copies;
whatever is done, the drawing holds together; a drawing renamed from its header.

Verified by:

- **R** the `edit` tests (e.g. `arrows_attach_and_follow`,
  `editing_a_lines_points`, `held_over_a_shape_an_arrows_end_attaches_inside`,
  `elbow_arrows_are_routed_and_follow`,
  `a_moved_box_snaps_to_another_ones_edges_and_centre`,
  `a_frame_moves_with_its_children`, `alt_drag_moves_copies`),
  `editing_keeps_a_drawing_whole` (random sessions: unique ids, valid stacking
  keys, labels, attached arrows and frame members pointing at what is there and
  back)
- **W** tools, attached and elbow arrows, points, Alt+drag, a dropped picture, a
  sticky note, a frame, the grid, the palette and a link, pinching
- **W** the labelled arrow (its line cut around the label, by its pixels) and
  the rename from the header (shortcuts kept out of the name)
- **R** `a_line_takes_a_label_as_an_arrow_does`
- the graph's model (`cargo test -p notekpr-web`)
  `drawings_link_with_notes_both_ways`
- **W** the drawing in the graph

## Pictures of drawings

PNG and SVG downloads show the whole drawing, copies what is selected (with its
labels, and what is in the frames among it); a frame selected on its own is
downloaded and copied alone, as in Excalidraw: what overlaps it (not what is in
another frame), cut to it with square corners, the picture its size without
padding, no frame outlined or named, its opacity kept.

Verified by:

- **R** `a_frame_alone_is_what_overlaps_it`, `what_is_selected`,
  `drawn_without_frames` (`export.rs`), `a_frame_alone` (`svg.rs`)
- **W** a frame selected alone: the Export menu says so, copied as SVG (its
  size, cut to it, no outline or name) and PNG (twice its size)

## Drawing together

Edits merge element by element and property by property (offline too); undo
takes back one's own changes only; others' pointers, selections and lasers
through encrypted presence; versions kept and restored.

Verified by:

- **C** `concurrent_edits_of_one_shape_both_stay`,
  `deleting_and_editing_at_once`, `stacking_order_merges`,
  `undo_takes_back_own_changes_only`,
  `concurrent_drawing_edits_converge_and_keep_both` (`tests/properties.rs`)
- **W** a second person's avatar, pointer and laser
- a stored version shown and restorable

## Pictures in drawings

A picture is a file of the vault the drawing names (stored once, encrypted),
inside drawing files written out; files coming in have theirs made files of the
vault (once, when the same picture is there); moving a drawing takes its
pictures.

Verified by:

- **C** `pictures_inside_become_links_and_back`,
  `a_drawings_pictures_come_along_unless_another_shows_them`
- **L** `pictures_in_drawings_are_files_of_the_vault`,
  `a_drawing_moves_with_its_pictures`
- **W** a picture dropped on a drawing

## Saved shapes

Each person's saved shapes (Excalidraw's library), in their Personal storage's
encrypted index (the quick notes' vault): kept from a selection (not pictures),
named after its first text, renamed, put in by a click or a drag — several
picked (Shift-click ranges, Ctrl-click) go in side by side on Excalidraw's
square grid, each with ids of its own —, picked ones exported or removed at
once, merged between devices, no drawing slot taken; `.excalidrawlib` imported
(once per shape) and exported, from the web and the CLI (`notekpr shapes`,
shapes named by their ids or the start of them); read and added through the
gateway (a person's own, not an agent's); the Markdown folder's
`Saved shapes.excalidrawlib`, written when they change and an edit of it merged
shape by shape against what it last held (a broken file left alone, a deleted
one written again); carried by account exports as `Saved shapes.excalidrawlib`.

Verified by:

- **C** the `library` tests (two devices adding at once, removal, snapshots and
  older apps keeping it,
  `shapes_are_renamed_and_found_by_the_start_of_their_ids`,
  `a_file_edited_elsewhere_merges_shape_by_shape`),
  `the_saved_shapes_are_a_file_beside_the_folders`
- **R** `items_are_laid_out_on_a_square_grid` (Excalidraw's own test),
  `a_name_comes_from_the_first_text`,
  `several_items_go_in_side_by_side_each_with_ids_of_its_own`
- **L** `crates/cli/tests/shapes.rs` (import, list — also as `shapes ls` — and
  export at a limit of 0 drawings; two devices; an oversized shape left out;
  `shapes_are_renamed_removed_and_exported_by_id`),
  `the_gateway_reads_and_adds_saved_shapes` and the agent and `--vault` gateways
  answering 404 (`agent.rs`), `saved_shapes_are_a_file_merged_shape_by_shape`
  (`mirror.rs`), `vaults_and_quick_notes_move_to_another_server` (drawings in
  their vaults, saved shapes in the export)
- `crates/web` `shapes_are_picked_one_by_one_or_in_ranges`
- **W** the saved-shapes steps (saved, put in by click and drag, a CLI import
  shown live, a dropped file, a picture refused, removed, exported; names shown
  and one renamed, read back by the CLI; two picked, dragged and clicked in side
  by side, one exported alone, Escape letting go, both removed)

## Agents and drawings

Agents list drawings, read their words or file, and make or change one from
Excalidraw's JSON.

Verified by:

- **L** `agents_read_and_make_drawings`

## Attachments beside their notes

Files added to a note (and a drawing's pictures) go to `attachments/` in its
folder (the quick notes stay flat), under a name no other file of the vault has,
linked by the shortest target that finds them; a note or drawing moved, or a
folder moved or renamed, takes along the attachments only it uses, wherever they
are — to `attachments/` where it lands, from beside it to beside it; files
something staying behind uses, and all of them while a user may be missing
(content waiting for a key), stay — and wiki links keep finding what they found
(another file of that name, a name taken there); the Markdown folder's moves
take nothing along; Notion imports put each file beside the note first showing
it; each file has a page: what it shows (pictures, videos, sound; never SVG or
HTML), *Used in* (notes linking or embedding, drawings showing it), rename,
move, download, trash.

Verified by:

- **C** `attachments::tests` (`a_note_takes_the_files_only_it_uses`,
  `files_beside_a_note_stay_beside_it_and_its_own_attachments_follow`,
  `a_file_a_drawing_shows_goes_with_it_alone`,
  `a_folder_moved_or_renamed_takes_its_notes_files_from_elsewhere`,
  `a_name_taken_there_gets_another_and_the_links_follow`,
  `links_never_turn_to_another_file_with_the_same_name`,
  `moving_a_file_keeps_links_to_it_and_to_its_namesakes`,
  `nothing_goes_along_while_a_user_may_be_missing`, …)
- **L** `a_note_moves_with_the_attachments_only_it_uses`,
  `pictures_in_drawings_are_files_of_the_vault`
- `cargo test -p notekpr-notion` `files_go_beside_the_notes_showing_them`
- **E** `test_attachments`, `test_attachments_beside_notes`

## Moving between vaults

Any note or folder one can write moves to another vault one can write to
(`Move to vault…` in the file tree's menu and a note's ⋯ menu; `mv --to-vault`):
a folder with its notes, folders (empty ones too), files, icons and order; the
attachments elsewhere its notes link to come along (to `attachments/` beside it
there); names taken there get a number; wiki links that wouldn't find a copy
there are rewritten; the originals, and the attachments no note staying behind
uses, go to the trash once the server has the copies; nothing moves while a
note's text hasn't all arrived; never into the quick notes, nor files on their
own.

Verified by:

- **C** `a_folder_moves_with_everything_in_it_and_the_files_its_notes_link_to`,
  `names_taken_there_are_avoided_and_links_follow_what_came_along`,
  `a_note_moves_with_the_files_it_links_to`,
  `nothing_moves_that_is_gone_or_has_not_all_arrived`
- **L** `a_folder_moves_to_another_vault_with_everything_in_it`,
  `quick_notes_move_to_a_vault_with_their_attachments` (a vault's note too)
- **E** `test_move_to_vault`

## Admin

Runtime instance settings: limits on accounts, agents, vaults and quick notes
(per person too, with each person's own allowance), read-only mode, the
instance's storage limit (every vault full at it), and what used to need a
restart — sizes, version history, deleting for good, rate limits, sign-in
lifetimes, the user directory — taking effect at once (request bodies too),
values that would stop the server refused; admin clients with scopes and their
own tokens that never reach a vault.

Verified by:

- **S** (`crates/server/tests/admin.rs`)
  `an_admin_client_manages_the_instance_but_never_reaches_a_vault` (every vault,
  note, key, people and WebSocket route refuses its token),
  `admin_clients_have_their_scopes_and_hand_out_no_more` (scopes, delegation
  without escalation, rotation, revocation),
  `ensure_keeps_a_client_as_configured`,
  `an_adminless_instance_has_no_administrators_among_its_people`,
  `limits_stop_new_accounts_vaults_and_agents`,
  `sizes_rates_and_sign_ins_change_without_a_restart`,
  `read_only_mode_keeps_everything_but_refuses_changes`,
  `a_full_database_fills_every_vault_until_there_is_room`
- `oidc.rs` `a_full_server_takes_no_new_accounts_but_lets_people_back_in`
- **L** `a_read_only_server_keeps_edits_until_it_accepts_them_again`
- **E** `test_admin` (limits, allowances and admin clients in Settings →
  Administration, the read-only banner, kept edits sent when it ends)

## Updates without downtime

The next version starts beside the running one on the same database: ready, it
serves reads and holds changes and live connections (then says to try again in a
moment) until the running one hands over — no new changes there, those under way
finish, its live connections hear it's a restart, the writer lease goes to the
next one — which reads the instance settings again and takes over writing
without losing or reordering a change; the old one answers reads a moment longer
and refuses changes with `restarting`; one stopping with nobody waiting stops at
once; a sign-in coming back from the identity provider then is refused before
it's used up, and finishes on the next one; the apps send a request refused with
`restarting` again, sign-ins included.

Verified by:

- **S** `the_next_version_takes_over_without_losing_a_change`, (`handover.rs`,
  two server processes and SIGTERM)
  `a_stopping_server_hands_over_to_the_next_one`,
  `a_server_nobody_takes_over_from_stops_at_once`, (`oidc.rs`)
  `a_sign_in_reaching_the_server_handing_over_finishes_on_the_next_one`
- unit tests in `crates/server/src/writer.rs` (held changes, waiting for those
  under way and for work in the background, a third server, one stopping before
  its turn)
- **L** (`api.rs` unit test)
  `sign_ins_are_sent_again_while_the_server_hands_over`

## Storage per vault

Each vault holds at most its storage limit (its own, else the instance's
default): counted from what the server stores (log, history, files; not what was
deleted for good); a full vault takes no new content — edits wait in the apps
and go out once it has room — while other vaults and everything but new content
go on; members see its id and size in its settings; administrators see vaults'
ids, owners and sizes (never names) and give one more room; quick notes have a
storage limit of their own per person.

Verified by:

- **S** (`admin.rs`) `quick_notes_have_a_storage_limit_of_their_own_per_person`
  (the instance's for quick notes, not per vault; a person's own; not among the
  listed vaults), `a_full_vault_takes_no_new_content_until_it_has_room`
  (refusals over REST and the WebSocket, `vault_full` to members and to people a
  note is shared with, deleting for good makes room, default and per-vault
  limits), `administrators_see_vaults_by_size_and_give_one_more_room` (only id,
  owner and size; scopes)
- `vault_storage_counts_what_the_vault_holds` (repo: the size follows every
  write, prune, purge, undo and erase),
  `full_vaults_are_counted_against_their_own_limit_or_the_default` (repo:
  `notekpr_vaults_full`)
- **C** `a_vault_is_full_at_its_limit`
- **L** `a_full_vault_keeps_edits_until_it_has_room`
- **E** `test_vault_storage` (the id and size in Vault settings, the full-vault
  banner, edits kept and sent once an administrator gives it room; full quick
  notes named as such, their limit under Accounts → Limits)

## Limits per person

On a server many people share: each person's requests (REST, WebSocket pushes,
(un)subscriptions, awareness) counted from every session and their agents, at
most 50 connections, and a daily write allowance over every change (at least 1
KiB each, counted before it's handled, refilling over a day; a new allowance
applying at once, on live connections too); a suspension refusing everything a
person and their agents ask, by administrators (not themselves, not an agent
alone) or by the server for a session that keeps going past its limits (never
for apps that wait as told; off with `auto_suspend_minutes: 0`), in the audit
log; administrators see who was turned away and how often in the last 24 hours
(`limited=true`); limits per address count IPv6 by /64; device codes looked up
and agents' tokens minted at the sign-in rate per person, an agent keeping 20
working tokens at most; apps keep edits held back and say when they go, and
don't push or reconnect before then (15 minutes at most).

Verified by:

- `crates/server` `person_limits` unit tests (one rate from every session,
  writes accepted while any is left, refusals of the last day, a session not
  waiting as told vs. apps that do, connections and forgetting), `ratelimit`
  `counts_ipv6_by_its_network`
- **S** (`person_limits.rs`)
  `a_persons_requests_count_from_every_session_and_their_agents`,
  `changes_count_against_the_daily_write_allowance`,
  `a_suspended_person_and_their_agents_are_refused_until_it_ends`,
  `administrators_dont_suspend_themselves_and_are_held_to_their_limits`,
  `a_session_that_keeps_going_past_its_rate_gets_its_person_suspended`,
  `a_person_has_at_most_fifty_connections`,
  `agents_tokens_count_against_their_owner` (none while the owner is suspended,
  at the sign-in rate per owner, 20 at most)
- **L** `changes_the_server_holds_back_wait_for_when_it_says`
- **E** `test_person_limits` (the banner and sync status, *Limited* on the admin
  page, more room, a suspension and lifting it)

## Home screen

A phone's or tablet's sign-in screen (Android, iPhone, iPad; not a computer, nor
notekpr opened from the home screen) offers to add notekpr to the home screen:
Android's browser dialog in one tap (`beforeinstallprompt`, kept by `boot.js`),
the steps where there is none (an iPhone, a dialog already used); put away (Not
now, Done, added) in that browser for good.

Verified by:

- **E** `test_home_screen` (the browser's real event kept; a stand-in dialog
  said no to and yes to; an iPhone's and an iPad's steps)


## Manual checks performed

* OIDC login against a real provider (Dex in Docker): discovery, PKCE,
  code exchange, ID token verification, automatic provisioning, redirect back
  into the app. No personal data in the server logs.
* Release WebAssembly bundle: ≈3.3 MB as built by `cargo` (≈740 KB with
  brotli), ≈2.7 MB after `wasm-opt -Oz`, which `scripts/build-web.sh` runs when
  binaryen is installed — always in the Docker image.
* Phone-width layout (390 px): drawer sidebar, compact header, side panel only
  on demand.
