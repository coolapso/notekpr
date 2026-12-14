#!/usr/bin/env python3
"""Browser end-to-end tests for notekpr (stdlib + chromedriver only).

Starts a development-mode server and chromedriver, then drives several
independent headless Chromium profiles as different users.

    python3 tests/e2e/suite.py --server target/debug/notekpr-server --web dist/web
    python3 tests/e2e/suite.py -k collab        # run only matching tests

The tests are in suite_*.py, by topic; common.py has `Env` and the helpers
they share. TESTS lists them in the order they run.

Screenshots are written to $NOTEKPR_E2E_OUT (default target/e2e).
"""
import argparse, sys, traceback

import suite_admin
import suite_comments
import suite_editor
import suite_files
import suite_keys
import suite_notes
import suite_offline
import suite_sharing
import suite_ui

# What the other entry points (cross_client.py, drawings.py, …) import from here.
from common import Env, uniq, check, severe_logs, new_note, new_vault, caret_to_end, cli_accepts, share, CAPTURE_DOWNLOADS, png_file  # noqa: F401


TESTS = [
    suite_keys.test_onboarding,
    suite_sharing.test_collab,
    suite_keys.test_devices_and_recovery,
    suite_keys.test_post_quantum_upgrade,
    suite_keys.test_post_quantum_signatures,
    suite_ui.test_features,
    suite_files.test_attachments,
    suite_files.test_attachments_beside_notes,
    suite_files.test_export_import,
    suite_files.test_notion_import,
    suite_keys.test_delete_account,
    suite_files.test_move_to_vault,
    suite_sharing.test_note_sharing,
    suite_sharing.test_public_notes,
    suite_sharing.test_invitations,
    suite_editor.test_tables,
    suite_editor.test_code_blocks,
    suite_editor.test_html,
    suite_editor.test_callouts,
    suite_editor.test_math,
    suite_editor.test_diagrams,
    suite_editor.test_colors,
    suite_editor.test_code_wrapping,
    suite_editor.test_vim,
    suite_editor.test_line_numbers,
    suite_editor.test_bullets,
    suite_editor.test_editor_mouse,
    suite_editor.test_editor_safety,
    suite_offline.test_local_copy,
    suite_ui.test_ui_basics,
    suite_ui.test_new_page_at_top,
    suite_offline.test_offline_tabs,
    suite_offline.test_offline_start,
    suite_ui.test_mobile,
    suite_ui.test_home_screen,
    suite_notes.test_quick_notes,
    suite_notes.test_vault_cards,
    suite_notes.test_vault_icons,
    suite_notes.test_entry_icons,
    suite_notes.test_tree_order,
    suite_notes.test_tree_menu,
    suite_notes.test_duplicate,
    suite_offline.test_copies_wait_for_catch_up,
    suite_offline.test_session_ended_while_away,
    suite_offline.test_outdated,
    suite_keys.test_membership_log_withheld,
    suite_keys.test_new_vault_signed_from_its_start,
    suite_sharing.test_note_recipient_never_added,
    suite_sharing.test_note_key_without_owner_proof,
    suite_comments.test_comments,
    suite_comments.test_mentions,
    suite_editor.test_dates,
    suite_ui.test_graph,
    suite_offline.test_recovered_copy,
    suite_ui.test_note_width,
    suite_admin.test_admin,
    suite_admin.test_vault_storage,
    suite_admin.test_person_limits,
    suite_sharing.test_vault_admins,
    suite_sharing.test_owners,
    suite_notes.test_undo_purge,
    suite_admin.test_device_code,
    suite_admin.test_app_sign_in,
]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--server", default="target/debug/notekpr-server")
    ap.add_argument("--web", default="dist/web")
    ap.add_argument("-k", default="")
    args = ap.parse_args()
    env = Env(args.server, args.web)
    failed = []
    try:
        for t in TESTS:
            if args.k and args.k not in t.__name__:
                continue
            print(f"• {t.__name__}")
            try:
                t(env)
            except Exception as e:
                failed.append(f"{t.__name__}: {type(e).__name__}: {e}")
                traceback.print_exc(file=sys.stdout)
                if env.server is None:
                    env.start_server()
    finally:
        env.close()
    print("FAILED" if failed else "ALL PASSED", f"({len(failed)} failing)")
    for f in failed:
        print(f"  ✗ {f}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
