# AGENTS.md

Guide for anyone — AI coding agents and humans — changing this repository.
Read this first; it is short on purpose and links to the detailed docs.

> **An agent working on its own?** Stop here: don't comment on issues or
> open pull requests. notekpr welcomes work done with agents only when a
> person drives them, and only on an issue the maintainer has assigned to
> that person ([Contributing](README.md#contributing)). Working for someone
> on an issue that isn't assigned to them yet: tell them to ask in the issue
> and wait.

> Not to be confused with [docs/agents.md](docs/agents.md), which documents
> the *product feature* that lets AI agents use notekpr as a knowledge base
> (CLI, Markdown folder, local HTTP gateway).

## What this is

notekpr is a self-hosted, local-first, **end-to-end encrypted**
Markdown notes platform with real-time collaboration, written entirely in
Rust: a zero-knowledge sync server, a browser client compiled to WebAssembly,
a command-line client, the CLI (sync daemon, Markdown mirror, agent
gateway), and a desktop app: the browser client in a window of its own
(Tauri), with a tray and a Markdown folder — a separate client, not the CLI.

| Doc | Read it when you… |
|---|---|
| [docs/architecture.md](docs/architecture.md) | need the big picture and why things are the way they are |
| [docs/protocol.md](docs/protocol.md) | touch the HTTP API, WebSocket messages or ciphertext formats |
| [docs/security.md](docs/security.md) | touch keys, crypto, authorization, logging or anything a server could learn |
| [docs/roles.md](docs/roles.md), [docs/comments.md](docs/comments.md) | change who may do what in a vault, or comments on notes |
| [docs/development.md](docs/development.md) | set up a machine, run things locally, run tests |
| [docs/acceptance.md](docs/acceptance.md) | want to know which test proves which requirement |
| [docs/features.md](docs/features.md) | add or change a user-facing feature (it lists every one) |
| [docs/getting-started.md](docs/getting-started.md), [writing.md](docs/writing.md), [drawings.md](docs/drawings.md) | change what the user guide describes |
| [docs/cli.md](docs/cli.md), [docs/operations.md](docs/operations.md) | change the CLI or deployment/ops behaviour |
| [docs/desktop.md](docs/desktop.md) | change the desktop app |
| [docs/own-editor.md](docs/own-editor.md), [agents.md](docs/agents.md) (+ `docs/*.example.md`) | change the Markdown folder as people and their agents use it |
| [docs/recovery.md](docs/recovery.md) | touch encrypted exports or `notekpr recover` |
| [docs/load-test.md](docs/load-test.md) | run or change the load test and its live view |

Known work and review findings are issues on the
[notekpr roadmap](https://github.com/users/coolapso/projects/5), a public
GitHub project; its README says what the columns, fields and labels mean.
Check it before starting something, and keep it current:

- Starting an issue: move it to *In progress*.
- Finishing it: the commit ends with a `Closes: #N` trailer (git's
  `Key: value` form, which GitHub reads too), so the push closes the issue
  and the project moves it to *Done*.
- Work you find: a new issue on the project, in *Backlog*, with its Kind's
  label: `gh issue create --project "notekpr roadmap" --label …`. Only the
  maintainer opens issues (everyone else starts a discussion), so do it when
  you work for the maintainer; otherwise say what you found.
- A vulnerability (a way around what docs/security.md promises) is never an
  issue, a commit message or anything else public before its fix is
  released: it goes in a draft security advisory (the Security tab, or `gh
  api repos/coolapso/notekpr/security-advisories`), or to the person you
  work for. SECURITY.md says what counts. Hardening that nobody can exploit
  yet may be an issue.
- Only the maintainer moves issues to *Ready* or sets their priority.

With `gh` (the project commands need the `project` scope: `gh auth refresh
-h github.com -s project`): `gh issue list`, `gh project item-list 5
--owner coolapso`, `gh project item-edit` (ids from `field-list`).

Settled decisions, and the hosted offering's work, are kept outside the
repository, in the maintainer's own notes. Their paths are in
`AGENTS.local.md` (git-ignored, one per machine) as `Decisions: <path>` and
`TODO: <path>`. If that file or a line is missing, ask the person you work
for and write it there. Read the decisions before proposing something they
may already settle, and add new ones there.

## Hard rules

Breaking one of these is a bug, even if everything compiles and tests pass.

1. **The server never sees plaintext.** Note text, titles, paths, file names,
   attachments, vault names and presence are encrypted on clients. If a
   feature seems to need plaintext on the server, it belongs in a client.
2. **All cryptography lives in `crates/core`** and has unit tests. Clients
   call it; they never hand-roll crypto or invent ciphertext formats.
3. **Wire formats are append-only.** Never renumber or reuse `Purpose`
   values (`crates/core/src/crypto.rs`) or change the envelope layout, AAD,
   HKDF labels or HPKE info strings — existing data would become unreadable.
   Protocol changes are additive under `/api/v1` (new optional fields use
   `#[serde(default)]`).
4. **No npm, Node.js or JavaScript packages. Ever.** The web UI is Leptos
   compiled to wasm32 and built with cargo + the `wasm-bindgen` CLI only. The
   few static files in `crates/web/static` are hand-written.
5. **Never log secrets or content:** no tokens, query strings, note content,
   titles, names or paths — on the server, in clients or in audit logs.
6. **Don't leak existence.** Vaults or notes the caller can't access return
   `404`, never `403`. People a single note is shared with get only that
   note's content under its own key — never the vault index, other notes,
   attachments, members (beyond what an owner proof shows,
   docs/security.md), or the note's history from before it was shared.
7. **Keep development mode working** (`--dev-mode`: sign in as any user name,
   one session per browser tab, CLI `--profile` + `--dev-user`). It is how
   multi-user features get tested. It must stay impossible to enable by
   accident in production.
8. **Migrations: data survives.** Since the data freeze (0.6.0),
   `crates/server/migrations/0001_init.sql` is the starting schema. Never
   edit an applied migration: every schema change is a new numbered file
   that upgrades the database in place (where SQLite can't change something
   in place, copy the table). From 1.0.0 on, every migration also works with
   the previous release (add, start using, drop a release later).

**Crates with rules of their own:** before changing anything under
`crates/server`, `crates/web`, `crates/editor` or `crates/desktop`, read
that crate's AGENTS.md ([server](crates/server/AGENTS.md),
[web](crates/web/AGENTS.md), [editor](crates/editor/AGENTS.md),
[desktop](crates/desktop/AGENTS.md)). Its rules are as binding as the ones
here: breaking one is a bug.

## Layout

Module names are files or folders under the crate's `src/`.

```
crates/core     shared by the server and every client (native + wasm32): crypto (envelopes, HPKE,
                signatures) · keys · engine (VaultReplica: apply, encrypt, defer, snapshot) · doc
                (yrs CRDT: vault index + notes) · protocol (every API/WS type) · memberlog
                (owner-signed membership log) · invitation · public (public links) · comments ·
                quick (quick notes) · library (saved shapes) · attachments, pictures · moving (to
                another vault) · order (the file tree's) · account_export · recover (offline) ·
                version · markdown, search, paths, textdiff, dates. Mind the names: drawing = a
                drawing as a CRDT, drawings = how many a vault may hold; crates/draw and
                crates/web have library modules of their own
crates/sync     the client sync engine both clients use (sans-IO): outbox (merge, hold, batch
                pushes, acks, refusals, rollback recovery) · edits (edit splitting) · members
                (membership log checks, whom to trust) · pq (post-quantum key checks, pins) ·
                snapshot (when one may be stored)
crates/server   axum + SQLite (its AGENTS.md: rules): routes/ (REST) · ws · sync (encrypted log,
                snapshots, key checks) · access (who may do what) · repo/ (all other SQL) · hub
                (EventBus) · writer (writer lease) · instance (runtime settings, read-only) ·
                person_limits · apps (OLDEST_APP_VERSION) · admin_clients · auth, oidc · blobs
                (file store) · embedded (the desktop app's own server) · page · migrations/
crates/editor   the live-preview Markdown editor (its AGENTS.md: rules). Pure model, native tests:
                text, change, state (EditorState, Transaction), decorations, syntax, commands,
                vim; code, html, math (+ crates/mhchem), diagram, callout, color. DOM view: view/
crates/draw     drawings (native + wasm32): scene, file, restore, obsidian,
                library · rough/, freehand/ (the hand-drawn look) · svg, export, embed · edit/
                (the editor's logic). Largely ports (PORTED.md) that follow upstream step for
                step so drawings come out number for number the same: keep them shaped like
                upstream, don't tidy them
crates/mhchem   mhchem's \ce{…} and \pu{…} as TeX: a port of mhchemParser (Apache-2.0, like the
                crate), its upstream tests
crates/diagram  Mermaid as SVG (merman, pinned: an alpha): a wasm module the app loads the first
                time a note shows a diagram, and a cargo workspace of its own (docs/development.md
                "Diagrams (Mermaid)" says why and how to replace it)
crates/notion   Notion's HTML exports as notes (sans-IO; only crates/web uses it, for its import)
crates/web      Leptos CSR → wasm32 (its AGENTS.md: rules): state/ (Core + Ui) · actions (user
                operations; NoteHost = the editor's Host) · views/ · render (reading view) ·
                drawing/ (the drawing editor, canvas) · graph/ (the graph view's data) · cache
                (IndexedDB) · ask · diagrams · desktop (inside the desktop app) · emoji/
                (scripts/emoji.py) · static/ (hand-written: boot.js, style.css, sw.js: the service
                worker, only with offline use on)
crates/cli      `notekpr`: cli (clap) → commands · session + livesync (sync) · mirror, folder_claim
                (the Markdown folder) · gateway, ops (local HTTP API) · hub, vault, store (local
                replica) · setup · manage, invitations, note_shares, public · transfer, recover.
                Its library is also what crates/desktop and crates/load run
crates/desktop  the desktop app (its AGENTS.md: rules): Tauri 2 around crates/web, its files built
                in (TAURI_CONFIG's build.frontendDist; placeholder/ without) · app (window, tray)
                · commands (IPC: capabilities/main.json, build.rs) · signin · folder, from_cli ·
                local (notes only on this computer) · update · notify · flatpak · paths, settings
crates/load     load test (`task load`): simulated people = real clients (the CLI's library)
                against the server image with CPU/memory limits; load-events: what it streams;
                load-ui: its live dashboard (wasm32, canvas)
tests/e2e       browser tests: run.sh → suite.py (TESTS, the runner; the tests in suite_*.py by
                topic, common.py: Env and shared helpers), cross_client.py, drawings.py,
                desktop.py; perf.py, import_perf.py · wd.py (stdlib WebDriver)
scripts/        build-web.sh, build-load-ui.sh · demo.py + demo-files/ · guide-shots.py (task
                docs:shots) · emoji.py, logo.py, social-card.html · licenses.py + licenses/
                (third-party notices) · check-docs.py, docs-theme.sh (docs site) ·
                release-publish.sh (task release's publishing), release-logins.sh,
                release-clients.sh, release-copr.sh, release-homebrew.sh (the formula and
                cask into the tap; test-homebrew.sh), release-flatpak-repo.sh (the
                Flatpak repository; test-flatpak-repo.sh), release-apt-repo.sh (the apt
                repository; apt-index.py: what apt reads; test-apt-repo.sh), repo-key.sh
                (either one's signing key, once), repo-page.sh (its front page) · ci-secret.sh (a secret every release
                shares, from Infisical), notekpr-secret.sh (one of notekpr's own) ·
                macos-dispatch.sh → macos-build.sh (macOS files on a remote Mac) ·
                test-s3.sh, clean-worktrees.sh
docs/site       the docs as a website (docs.notekpr.md): Hugo with the Dockleaf theme, copied
                into themes/dockleaf; data/docs.yaml lists its pages
packaging/      the CLI's and the desktop app's release builds: GoReleaser in Docker (Dockerfile:
                Ubuntu 22.04, the oldest the app is for; run.sh) · systemd/, desktop/, rpm/
                (COPR), flatpak/, apt/ (its repository's key and front page), homebrew/
                (the tap's formula and cask), windows/ (NSIS), macos/ (on a Mac: task
                build:macos; GitHub's runner as fallback: .github/workflows/macos.yml) ·
                screenshots/
fuzz/           fuzz targets, a separate workspace (fuzz/run.sh, task fuzz)
vendor/yrs      yrs 0.28 with fixes for panics found by fuzzing, via [patch.crates-io]; the
                changes are in vendor/yrs/NOTEKPR.md — re-apply on upgrade
deploy/         Kubernetes manifests, Dex (dev OIDC), examples/ (optional reverse proxies: Caddy,
                Traefik — never required, TLS is the operator's choice)
.agents/skills  skills for agents working on notekpr (.claude/skills links here)
(root)          Dockerfile, docker-compose*.yml, Taskfile.yml, .goreleaser.yaml
```

Searches (ripgrep and tools built on it) skip what `.ignore` lists: the
third-party notices, `Cargo.lock` files, the emoji table and `vendor/`;
`rg --no-ignore` (or `rg -uu`) reaches them, e.g. `vendor/yrs`.

## Commands

Requires Rust ≥ 1.96 (`Cargo.toml`'s `rust-version`, what the editor's
math needs) with the `wasm32-unknown-unknown` target and the `wasm-bindgen` CLI **exactly**
matching the crate pin in `crates/web/Cargo.toml` (currently 0.2.130). The
same pin is in `crates/editor`, `crates/load-ui`, `crates/diagram` and the
Dockerfile's `WASM_BINDGEN_VERSION`: upgrade them all together with the
CLI.
Distribution packages are fine; rustup is not required. `task setup` checks
everything.

```sh
task dev                         # build + run a dev-mode server on http://localhost:8080
task demo                        # a dev-mode server with demo users, vaults and shared notes (:8099)
task web:watch                   # rebuild the web client on change (then reload the browser)
task cli -- --profile alice ls Family   # run the CLI;  task cli:login DEV_USER=alice
task desktop                     # the desktop app (unoptimized web client inside); -- --profile bob for a second person
task fmt / task lint             # rustfmt; clippy with warnings as errors
task test                        # all Rust tests
task test:e2e -- -k sharing      # browser tests (chromium + chromedriver + python3)
task test:editor                 # the editor's DOM view in headless Chromium (wasm-bindgen-test)
task docs:serve / task docs:check   # the docs as a website (:8091); build it and check its links (hugo)
task docs:shots                  # the user guide's screenshots, from a demo of their own (chromium)
task ci                          # exactly what CI runs: ci:check (incl. audit) + ci:image + ci:clients
```

Every other task (load test, S3 test, release builds, `task release`, …):
`task --list`. Without go-task, see the plain commands in the
[Taskfile](Taskfile.yml) or [docs/development.md](docs/development.md).

## Before you call a change done

- `task fmt`, `task lint` and `task test` pass. Run the relevant browser test
  (`task test:e2e -- -k <name>`; the browser ↔ CLI tests are `cross_client`
  and `drawings`, the desktop app's `desktop`)
  for UI changes, and the whole suite for changes to sync, keys or the
  editor.
- New behaviour has a test at the right level:
  - crypto, formats, CRDT, Markdown → unit tests in `crates/core`
  - API, authorization, sync rules → `crates/server/tests/`, one file per
    topic (real client-side crypto against an in-process server)
  - outbox, refusals, snapshots, membership-log rules → unit and property
    tests in `crates/sync` (`src/tests.rs`, `tests/properties.rs`)
  - CLI, mirror, gateway → `crates/cli/tests/`
  - the desktop app: its native side → unit tests in `crates/desktop`;
    what it does end to end → `tests/e2e/desktop.py`
  - editor model, syntax, commands → unit and property tests in
    `crates/editor` (native); the editor's DOM behaviour (typing, IME,
    selection, native edits) → `crates/editor/tests/browser.rs`
    (`task test:editor`)
  - UI flows → `tests/e2e/suite_*.py`, one file per topic, listed in
    `suite.py`'s TESTS (several users = several browsers)
  - load test → unit tests in `crates/load`, `crates/load-events`
- Docs follow the code: API or wire change → `docs/protocol.md`; anything
  about keys, trust or metadata → `docs/security.md`; new CLI commands →
  `docs/cli.md`; requirement coverage → `docs/acceptance.md`. The docs are
  also the docs site: a new doc goes into `docs/site/data/docs.yaml`, and
  `task docs:check` passes (docs/development.md, "The docs site").
- **Feature lists stay current.** A new user-facing feature, or a change to
  one (including its shortcuts), goes into the feature lists in the same
  change: `docs/features.md` (every feature) and, for headline features,
  the README's Features, which stay short (a line or two per area). Remove
  what no longer exists. The website follows them: it lives in the private
  [notekpr-cloud](https://github.com/coolapsotech/notekpr-cloud) repository
  (`site/features.html`, "In the box" on `site/index.html`, and what
  `site/compare.html` says notekpr lacks) — update it there too, as its
  AGENTS.md says.
- **The user guide stays true.** `docs/getting-started.md`,
  `docs/writing.md` and `docs/drawings.md` explain the app in plain words
  to people who only use it. A change to what they describe (a button's
  name or place, a shortcut, what to type) updates them in the same
  change, and their screenshots when they show it (`task docs:shots`,
  then look at them); a new feature someone would look for there gets a
  few lines.
- **The demo shows every feature.** A new or changed user-facing feature
  gets demo data in `scripts/demo.py` in the same change, so that
  `task demo:reset && task demo` lets anyone see it working end to end. The
  demo creates its data through the CLI; if the CLI can't create it yet, add
  the command when it fits the CLI (the way icons were added), otherwise add a
  line to the "Things to try" list in alice's *Start here* note (e.g.
  browser-only settings). Then run the demo and click through what changed.
- **Dependencies carry notices.** A crate added, removed or upgraded:
  `task licenses`, and commit what it changes (`task licenses:check`, which
  CI runs, fails otherwise); another Rust in the Dockerfiles: `task
  licenses:std RUST=x.y.z` first. Code or data copied or ported into
  notekpr's own crates goes into `OWN` in `scripts/licenses.py`, with its
  notice.
- Its issue on the roadmap closes with the commit (`Closes: #N`); a step of a
  bigger issue is ticked in it, not deleted.
- **Reviews.** Before a change is merged, the maintainer has it reviewed by
  an agent of another model family, and anything touching keys, trust or
  what the server learns by a cryptography review too. You don't need to;
  if you have the means, you're welcome to. Working for the maintainer,
  follow [.agents/skills/independent-review](.agents/skills/independent-review/SKILL.md).

## Things that are easy to get wrong

The server's, the web client's, the editor's and the desktop app's are in
their crate's AGENTS.md (see "Crates with rules of their own" above).

**Sync and keys**
- Updates are yrs v1 updates, encrypted per object, appended to a per-vault
  sequence log. Applying is idempotent; pushes are idempotent per
  `client_update_id`. A snapshot's `covers_seq` must cover every update of
  that object the client applied (see protocol.md §6).
- Vault keys have epochs `1, 2, …`; individually shared notes have *document
  keys* whose epochs have the top bit set (`0x8000_0001`, …). The envelope's
  epoch says which key decrypts it (`VaultReplica::decrypt_object`). Always
  encrypt through `VaultReplica::encrypt_object`, never directly with the
  vault keyring.
- The server refuses content of a shared note under an outdated key with
  `412 stale_key`; clients reload keys and re-send. Content that arrives
  before its key is deferred and replayed (`Deferred`, `retry_deferred`).
- Rotating a vault key must also rotate the document keys of its shared notes.

**Builds and tests**
- `crates/diagram` (merman) is a cargo workspace of its own, with its own
  `Cargo.lock`: never make it a member of the root workspace. merman turns
  on serde_json features (`preserve_order`) that would change every other
  crate's JSON in a `--workspace` build. The Taskfile's fmt, lint, test and
  audit cover it with `--manifest-path`.
- The CLI's and the server's tests are one test program each, `cli` and
  `server`, linked once instead of once per file: a new file in their
  `tests/` goes into `tests/main.rs` as a `mod` (a test fails if it
  doesn't). One file's tests: `cargo test -p notekpr-cli --test cli mirror::`.
- Build the web crate with `CARGO_TARGET_DIR=target-web` (the Taskfile and
  `tests/e2e/run.sh` do) so native and wasm builds don't keep invalidating
  each other.
- `scripts/build-web.sh` replaces its output directory (`dist/web` by
  default) on every run.
- Browser tests start their own server and chromedriver on free ports with a
  temporary database; screenshots land in `target/e2e/`. Python buffers output
  when redirected — use `python3 -u` to follow progress.
- Manual CLI runs (`task cli`, `task cli:login`) create real profiles under
  your config directory (CLI tests use temporary ones); remove throwaway ones
  with `notekpr --profile NAME logout --forget --yes`.
- Don't `pkill -f` broad patterns like `notekpr`: they can match your own
  shell's command line. Kill by PID.
- The CLI's release builds (`task build:clients`) run GoReleaser in Docker
  (`packaging/Dockerfile`; tools pinned there with their checksums). Its
  Rust builder expects binaries in `target/<target>/release`, so don't set
  `CARGO_TARGET_DIR` for it: `packaging/run.sh` mounts `target-release/target`
  there instead. Packaging changes → `task ci:clients`, from the main
  checkout: in a worktree the container can't read git (its `.git` points
  outside what is mounted), so the version comes out as "none" and the
  desktop app's build refuses it.

## Git

- Default branch is `main`; releases are made from it (`task release`).
- Commit messages follow [Conventional Commits](https://www.conventionalcommits.org),
  in the imperative: `feat: add …`, `fix: …`, `docs: …`, `refactor: …`,
  `test: …`, `build: …`, `ci: …`, `chore: …`; `!` after the type for a
  breaking change. The next version is computed from them
  ([docs/development.md](docs/development.md#releases)). Keep commits small
  and focused.
- Merge commits too (`chore: merge …`): `task release` checks every commit
  since the last release, merges included, and stops at one that isn't.
- Formatting-only or other mechanical changes go in their own commit (`style: …`).
- Never commit `target*/`, `dist/`, `data/`, `.env` or databases
  (`.gitignore` covers them). `Cargo.lock` is committed; release builds use
  `--locked`.
- A worktree (an agent working beside another gets one; Claude Code puts
  them in `.claude/worktrees/`) builds its own `target/` and `target-web/`:
  tens of GB each. Once its commits are on main, remove it with its branch:
  `task clean:worktrees` removes every worktree whose work is all on main
  and that has nothing uncommitted, and keeps one changed in the last hour
  (an agent may still be working there).
