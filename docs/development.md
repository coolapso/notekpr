# Development

## Layout

What each crate and folder of the repository holds, and the rules for
changing them, are in [AGENTS.md](../AGENTS.md#layout).

## Development dependencies

Run `task setup` to check what you have; it prints what's missing and how to
get it.

| Tool | Needed for | Arch package | Elsewhere |
|---|---|---|---|
| Rust ≥ 1.96 (`rustc`, `cargo`, `clippy`) | everything | `rust` | distro package or rustup |
| `wasm32-unknown-unknown` target | the browser client | `rust-wasm` | `rustup target add wasm32-unknown-unknown` |
| `wasm-bindgen` CLI **0.2.130** exactly | the browser client | `wasm-bindgen` (if it is 0.2.130) | `cargo install wasm-bindgen-cli --version 0.2.130 --locked` |
| go-task | the `task …` shortcuts (optional) | `go-task` | taskfile.dev |
| `wasm-opt` | smaller release web builds (optional) | `binaryen` | binaryen releases |
| Chromium + chromedriver, Python 3 | browser tests (`task test:e2e`) | `chromium` (includes chromedriver), `python` | matching Chrome/Chromium + chromedriver |
| Python ≥ 3.11 | the third-party notices (`task licenses`, `task licenses:check`), the docs site's check | `python` | distro package |
| cargo-deny | supply-chain checks (`task audit`) | `cargo-deny` | `cargo install cargo-deny --locked` |
| Docker + Compose | container image, Docker dev stack, local Dex for OIDC, the load test (`task load`), the S3 file store's test (`task test:s3`, with Garage) | `docker`, `docker-compose`, `docker-buildx` | Docker docs |
| WebKitGTK 4.1, GTK 3 (with headers) | the desktop app (`crates/desktop`, built by `task test` and `task lint`) | `webkit2gtk-4.1` | Debian, Ubuntu: `libwebkit2gtk-4.1-dev librsvg2-dev` |
| dbus-daemon | the desktop app's tests (`task test`: a private message bus, where the system's Flatpak services are played) | `dbus` | Debian, Ubuntu: `dbus` |
| libayatana-appindicator | the desktop app's tray, when it runs | `libayatana-appindicator` | Debian, Ubuntu: `libayatana-appindicator3-dev` |
| sway, WebKitWebDriver, dbus-run-session | the desktop app's browser test (`tests/e2e/desktop.py`; skipped without them) | `sway`, `webkit2gtk-4.1`, `dbus` | Debian, Ubuntu: `sway webkit2gtk-driver dbus` |
| flatpak, appstreamcli | packing the desktop app's Flatpak (`task release`, `task build:flatpak`) | `flatpak`, `appstream` | Debian, Ubuntu: `flatpak appstream` |
| AWS CLI v2, gpg, ostree | publishing the desktop app's Flatpak and the `.deb` packages to their repositories (`task release`; their tests, `task test:flatpak:repo`, `task test:apt:repo`; ostree: the Flatpak's only) | `aws-cli-v2`, `gnupg`, `ostree` | distro packages; AWS's own installer |
| Hugo ≥ 0.168 (the standard edition is enough) | the docs site (`task docs:serve`, `task docs:check`, `task ci`) | `hugo` | a single binary from Hugo's GitHub releases |

The `wasm-bindgen` CLI must match the `wasm-bindgen` crate pinned
(`=0.2.130`) in `crates/web/Cargo.toml`, `crates/editor/Cargo.toml` and
`crates/load-ui/Cargo.toml`; the Dockerfile installs the CLI version in its
`ARG WASM_BINDGEN_VERSION`. `scripts/build-web.sh` and
`scripts/build-load-ui.sh` check the CLI against their crate's pin. When you
upgrade, upgrade all of them together with the CLI. A `cargo install` puts
it in `~/.cargo/bin`, which then has to come before `/usr/bin` in `PATH`.

**Not needed:** rustup (distribution Rust packages work), Node.js, npm or any
JavaScript tooling (only publishing the docs site runs one, Cloudflare's
wrangler: [The docs site](#the-docs-site)). The few static files of the web client
(`crates/web/static`: `index.html`, a small `boot.js` loader, `style.css`,
the `sw.js` service worker, an icon and a web app manifest) are
hand-written. The server needs no external database: it embeds SQLite.

## Common tasks

A [Taskfile](../Taskfile.yml) ([go-task](https://taskfile.dev)) wraps the
commands below; `task` lists them all.

```sh
task setup                    # check the toolchain and say what's missing
task dev                      # dev server on http://localhost:8080 (no OIDC), data in ./data, with an admin client
task dev:adminless            # the same, admin-less: no administrators among the people, only admin clients
task demo                     # a demo with users, vaults and shared notes on http://localhost:8099
task load                     # load test with a live view on http://localhost:8098 (needs Docker)
task docs:serve               # the docs as a website on http://localhost:8091, updated as you edit them
task web:watch                # in a 2nd terminal: rebuild the web client on change, then reload the browser
task cli:login DEV_USER=bob   # sign the CLI in as a test user (profile "bob")
task cli -- --profile bob ls Family   # run any CLI command
task desktop                  # the desktop app (choose http://localhost:8080 in it); task desktop -- --profile bob for a second person;
                              # its settings and data in data/desktop, apart from an installed app's (it runs beside it)
task build:desktop            # the desktop app's release build, the optimized web client inside
task test                     # all Rust tests;  task test:e2e -- -k collab  for browser tests
task test:editor              # the editor's DOM view in headless Chromium (wasm-bindgen-test)
task test:s3                  # attachments in S3-compatible storage (Garage in Docker)
task fmt                      # rustfmt (default style); CI checks it with task fmt:check
task lint                     # clippy, warnings are errors
task ci                       # exactly what CI runs: checks, every test, audit, the images
task audit                    # supply-chain checks (cargo deny check)
task licenses                 # the third-party notices, after changing dependencies
task dev:reset                # wipe the dev database
task build                    # debug build of server, CLI and web client;  task build:release  for release builds
task check:wasm               # build the core for wasm32 (catches wasm-only issues)
task backup                   # a timestamped backup of ./data into backups/ (keeps the newest 10)
task docker:dev               # the dev server in Docker (docker:dev:oidc adds Dex, docker:dev:down stops it)
task clean                    # remove build outputs (keeps the dev database)
task clean:worktrees          # remove git worktrees whose work is all on main, with their build outputs
```

Cargo never deletes a build it no longer needs: every change to a crate's
dependencies or features, and every Rust update, builds new copies beside
the old ones, so `target/` grows by tens of GB over weeks. `task clean`
every few weeks, or after a Rust update, keeps it in check (the next build
starts from scratch).

## A demo with data

```sh
task demo          # builds, creates the data on the first run, serves http://localhost:8099
task demo:reset    # start over
task demo:cli -- --profile bob vault list   # the CLI as one of the demo users
```

[`scripts/demo.py`](../scripts/demo.py) (Python standard library) starts a
development-mode server with its own database and CLI profiles in
`data/demo/` (apart from `task dev`'s, so both can run; `task dev:reset`
deletes both) and fills it through the real CLI, so everything is encrypted
like any other data:

| User | Owns | Shared with them |
|---|---|---|
| alice | *Home* (~35 linked notes for the graph, pictures, quick notes, history, a note in the trash), *Work*, *Family*, *Assistant* (with an agent), *Old projects* (archived) | *Book club*, *Garden club*; Bob's *Training plan* and Carol's *Logo ideas* as single notes |
| bob | *Book club*, *Running* | *Family* (editor) |
| carol | *Design* | *Family* (viewer), *Book club*; Alice's *Apple pie* and *Design brief* as single notes |
| dave | — | *Work* (editor) |
| eve | *Garden club* | — |

Icons, tables, tasks, code, footnotes, heading links, a link to a missing
note and edits by several people are all in there; alice is also the
server's administrator. *Start here* in alice's *Home* lists things to try,
including what the script can't set up (favorites, settings, pictures, …).

Sign in as one of them (one per tab). A browser is a new device of its user:
choose **Approve from another device** and the running demo approves it
within a couple of seconds (`--no-approve` turns that off; the recovery keys
are in `data/demo/recovery-keys.txt`). The server's log goes to
`data/demo/server.log`. `task demo -- --seed-only` stops once the data is
there; `task demo -- -v` prints every CLI command it runs. The script
refuses to seed a server that isn't in development mode. To change the
content, edit the script and `task demo:reset`. Port 8099 taken? `task demo
DEMO_LISTEN=127.0.0.1:8097`. To put the demo online for others, resetting
itself every hour: [operations.md §10](operations.md#10-a-public-demo).

**Keep it complete.** The demo is meant to show every user-facing feature,
so it doubles as a hands-on end-to-end check: after `task demo:reset && task
demo` you can click through everything with real, encrypted data from
several users. A new or changed feature gets demo data in the same change
(the rule is in [AGENTS.md](../AGENTS.md#before-you-call-a-change-done)):
created through the CLI where it can be, otherwise as a line in the "Things
to try" list of alice's *Start here* note. Seeding stops at the first CLI
command that fails, and the server log is in `data/demo/server.log`, so a
broken CLI or server path shows up while seeding too.

## A load test you can watch

```sh
task load                                  # 10 levels, 100 → 1000 people, against the server image (1 CPU, 512 MB); live view on :8098
task load LEVELS=1 DURATION=2m             # one crowd of 100
task load USERS=300 STEP=300 LEVELS=3 CPUS=2 MEMORY=1g
task load REALISTIC=1 USERS=500 STEP=500   # people as busy as real ones
task load:native                           # no Docker: a local server process, no limits
task load:remote SERVER=https://…          # a throwaway dev-mode server elsewhere
```

Simulated people — real clients with real keys and encryption — sign up,
share vaults, type together, upload pictures; the crowd grows level by
level and the server is killed in each, for longer each time; at the end
every copy of every note is compared. Needs Docker (`task load`
builds the image). What it measures and how: [load-test.md](load-test.md).

## Run locally with several users (no OIDC)

```sh
cargo build -p notekpr-server
CARGO_TARGET_DIR=target-web PROFILE=dev ./scripts/build-web.sh   # or omit PROFILE for an optimized build
./target/debug/notekpr-server --dev-mode --web-dir dist/web
```

A dev build of the web client is unoptimized (~15 MB): its first load takes
a second or two, the optimized one well under one. Its function names are
left out, so stack traces in the browser console show `wasm-function[…]`
(panic messages keep their file and line); build with `WASM_NAMES=1` to keep
them, at about 6 seconds per first load.

Open <http://localhost:8080> and sign in as `alice`. Open a **second tab**
(or another browser) and sign in as `bob`: each tab keeps its own session, and
each user gets their own device keys in the browser. Share a vault from alice
to bob (vault menu → Share vault, search "bob") and edit the same note in both
tabs to see live collaboration, presence and cursors.

`task dev` also sets up an admin client called `dev`, with every scope and
a fixed token (the Taskfile's `DEV_ADMIN_TOKEN`, through `notekpr-server
admin-client ensure`; the task prints a `curl` line to start from), to try
the admin API as a billing system would
([operations.md](operations.md#admin-clients-scripts-and-services)):

```sh
curl -H "Authorization: Bearer notekpr_a_dev-admin-token-for-this-machine-only" \
     -X PATCH http://localhost:8080/api/v1/admin/settings \
     -H 'Content-Type: application/json' -d '{"read_only": true}'
```

The CLI supports multiple users via profiles:

```sh
cargo run -p notekpr-cli -- --profile alice login --server http://localhost:8080 --dev-user alice
cargo run -p notekpr-cli -- --profile bob   login --server http://localhost:8080 --dev-user bob
```

With Docker: `task docker:dev` (`docker compose -f docker-compose.dev.yml up
--build`); `task docker:dev:oidc` (`--profile oidc`) also runs a local Dex
OIDC provider on port 5556 and an OIDC-enabled notekpr on
<http://localhost:8081> — this profile uses host networking, so it works on
Linux only. `task docker:dev:down` stops the stack and keeps its data.

## Tests

```sh
cargo test -p notekpr-core      # crypto, key hierarchy, CRDT model, diffs, markdown, search
cargo test -p notekpr-server    # end-to-end API tests with real client-side crypto
cargo test -p notekpr-editor    # editor model: change sets, incremental blocks, commands, syntax
cargo test -p notekpr-sync      # the shared sync engine: outbox, refusals, no-loss property test
cargo test -p notekpr-web       # safe rendering, zip
cargo test -p notekpr-cli       # sync engine, mirror, gateway against an in-process server
cargo test -p notekpr-load -p notekpr-load-events   # the load test: world, outages, metrics, verdict
tests/e2e/run.sh                     # headless browsers: every UI flow (TESTS in suite.py:
                                     # onboarding, collaboration, devices and recovery, offline,
                                     # attachments, note sharing, tables, editor, mobile, icons,
                                     # graph, …) — then browser ↔ CLI mirror sync,
                                     # then the desktop app's (tests/e2e/desktop.py)
cargo test -p notekpr-desktop   # the desktop app: settings, sign-in's loopback, links, its CSP
```

The browser suite starts its own dev-mode server on a free port with a
temporary database; screenshots land in `target/e2e/` (`NOTEKPR_E2E_OUT`
changes that). It runs `/usr/bin/chromium`; for another browser set
`NOTEKPR_CHROME=/path/to/chrome` (with a matching chromedriver on `PATH`).
`-k NAME` (`task test:e2e -- -k collab`) runs only the tests whose name
contains NAME; the browser ↔ CLI tests are `cross_client` and `drawings`
(drawing in the browser, checked with the CLI), the desktop app's `desktop`.
The suite's tests are in `tests/e2e/suite_*.py`, one file per topic
(`suite_editor.py`, `suite_sharing.py`, …); `suite.py` lists them in TESTS,
in the order they run, and `common.py` has `Env` (the server and
chromedriver) and the helpers several of them use.

The CLI's and the server's tests are one test program each, `cli` and
`server` (`tests/main.rs` lists their files, and a test fails if one is
left out): linked once, not once per file. One file's tests:
`cargo test -p notekpr-cli --test cli mirror::`.

The desktop app's test (`tests/e2e/desktop.py`) runs the real app — a debug
build with the web client inside — in a headless sway on a private D-Bus,
with a home folder of its own, driven by WebKitGTK's own WebDriver
(`WebKitWebDriver`, which starts the app; `TAURI_WEBVIEW_AUTOMATION=true`
lets it). The system's dialogs (the folder picker, its questions) are out of
a WebDriver's reach: debug builds answer them from
`NOTEKPR_DESKTOP_TEST_FOLDER` (yes, and that folder), release builds don't
read it; likewise the system's notifications, which debug builds write to
the file `NOTEKPR_DESKTOP_TEST_NOTIFICATIONS` names and click at once.
WebKitWebDriver reads elements' text as empty: the test finds
elements by their text in the page instead.

Property tests (`proptest`) run with `cargo test`; `PROPTEST_CASES=20000`
searches harder. Fuzz targets for everything that parses untrusted input
(Markdown, HTML in notes, diffs, envelopes, protocol JSON, zip import, CRDT
updates) and for the editor's model live in `fuzz/` (a separate workspace)
and run on the stable toolchain — libFuzzer with coverage instrumentation
through `RUSTFLAGS`, no nightly needed:

```sh
task fuzz                 # every target, 60 s each
fuzz/run.sh crdt 600      # one target, longer
```

A crash or out-of-memory input is written to `fuzz/artifacts/`; add it as a
unit test next to the fix (the CRDT allocation guard in `crates/core/src/doc.rs`
came from this). With nightly and `cargo-fuzz`, `cargo fuzz run <target>`
works too and adds AddressSanitizer.

Also build the core for the browser to catch wasm-only issues:

```sh
task check:wasm
# or:
CARGO_TARGET_DIR=target-web cargo build -p notekpr-core --target wasm32-unknown-unknown
```

### Editor browser tests

The editor's DOM view (typing, Enter and list continuation, tables, IME
composition sequences including Safari's event order, selection mapping,
undo/redo, remote edits, native DOM edits, drag and drop, teardown) is tested
in headless Chromium with `wasm-bindgen-test`. Its runner,
`wasm-bindgen-test-runner`, comes with the `wasm-bindgen` CLI (same pinned
version); it drives Chromium through `chromedriver`:

```sh
task test:editor
# or:
CARGO_TARGET_DIR=target-web CHROMEDRIVER=$(command -v chromedriver) \
  CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test -p notekpr-editor --target wasm32-unknown-unknown --test browser
```

Add `-- --nocapture` to see the typing-latency line of `typing_on_a_large_note`.
For the latency in the real app (CRDT, sync, Leptos around the editor), run
`python3 tests/e2e/perf.py --server target/debug/notekpr-server --web dist/web`:
it types into a 5,000-line note and prints median/p95 per keystroke.
How the page copes while a big import arrives from another device (a
generated export of `--notes` linked notes and `--files` other files,
written into a CLI mirror a few at a time, as a tool would):
`python3 tests/e2e/import_perf.py --server target/release/notekpr-server --cli target/release/notekpr --web dist/web`.
It prints how busy the page was per 10 s, its longest task and how long
after the last file it settled.

## Supply-chain checks

```sh
task audit                # or: cargo deny check
```

`cargo deny check` checks advisories (RustSec), licenses, banned crates and
sources as `deny.toml` sets them (`task ci` runs it too). `Cargo.lock` is
committed; release images are built with `--locked`.

### Third-party notices

```sh
task licenses             # after changing dependencies: writes docs/licenses.md and crates/web/static/licenses.html
task licenses:check       # fails when they're out of date (task ci:check runs it)
task licenses:std RUST=1.99.1   # after moving the Dockerfiles to another Rust: its standard library's notices
```

`cargo deny` checks that notekpr may use every licence; this is the other
half: the copyright notices and licence texts those licences ask to go with
every copy, compiled or not. `scripts/licenses.py` writes them as one list
for all the builds together (a notice too many does no harm), from the
crates' own files:

- **What's in a build:** for each program (the server; the web app and its
  diagram module, `crates/diagram` being a workspace of its own; the CLI;
  the desktop app), `cargo metadata` for each target it is released for,
  followed from the program's crate along normal and build dependencies,
  not development ones.
- **What a crate gets:** its licence and notice files as it ships them
  (`LICENSE*`, `COPYING*`, `NOTICE*`, `COPYRIGHT*`, `THIRD_PARTY*`): its own
  at its top, and those of what it has inside from elsewhere anywhere below
  (ring's `third_party/fiat/LICENSE`, merman's `THIRD_PARTY_LICENSES/`). Of a
  choice for its own ("MIT OR Apache-2.0"), notekpr takes the first licence
  of the script's `PREFERRED` that `deny.toml` allows, and the other
  licences' files are left out. A crate that ships no licence text of its
  own gets the standard one from `scripts/licenses/`, with its authors as its
  `Cargo.toml` names them; a licence with no text there stops the script: add
  it (from [SPDX](https://spdx.org/licenses/)). A notice a crate needs but
  doesn't ship (Microsoft's WebView2 loader, which `webview2-com-sys` links
  into the Windows desktop app) is in the script's `EXTRA`, its text in
  `scripts/licenses/`. MPL-2.0 crates also get a line saying where their
  source is (crates.io, unchanged), as that licence asks.
- **What notekpr's own code holds from elsewhere** (the script's `OWN`): the
  drawings' ports (`crates/draw/PORTED.md`), mhchem, the fonts, the emoji
  data. Code or data copied or ported into notekpr's own crates goes there,
  with its notice.
- **Rust's standard library**, in every program: its licence, and the crates
  it is built from (`STD_CRATES`: gimli, hashbrown, …), which cargo doesn't
  show, with compiler-builtins' notices (LLVM's compiler-rt, musl's libm).
  Those come from a copy in `scripts/licenses/std/`, for the Rust the
  releases are built with (the Dockerfiles'): `task licenses:std RUST=1.99.1`
  writes it from that Rust's `library/Cargo.lock` and crates.io (checked
  against the lock's checksums), and `task licenses:check` fails once the
  Dockerfiles move to another Rust. (COPR's builds use their own Rust, a
  little older or newer: the same crates, as a rule.)

Every build carries them: the web app as `/licenses.html`, which opens
without signing in (Settings → Account links it as *Licences*;
`scripts/build-web.sh` writes the version and a link to its source into it);
the server's image as `/usr/share/notekpr/THIRD_PARTY_LICENSES.md`; the CLI's
and the desktop app's packages as `THIRD_PARTY_LICENSES.md` next to `LICENSE`
(in the archives, `/usr/share/doc/<package>/` in a .deb,
`/usr/share/licenses/<package>/` in an .rpm and the AUR's,
`/app/share/licenses/md.notekpr.Notekpr/notekpr-desktop/` in the Flatpak,
which has the tray libraries' own in `tray/` beside it),
`THIRD_PARTY_LICENSES.txt` next to `LICENSE.txt` in the Windows installers and
the macOS app. The docs site shows it as *Licences*, saying the release it was
built from: the licences ask for the notices to travel with each copy, so the
site is an extra, for reading before installing anything.

Both files are generated and committed: never edit them by hand. `task
licenses:check` fails when the dependencies changed without them, so a new
dependency can't ship without its notice. The script needs only Python's
standard library and cargo; it reads the crates where cargo keeps them,
downloading any it doesn't have yet.

**CI** is a fresh developer machine: the workflows in `.github/workflows/`
only install the tooling and then run tasks — `task setup`, then `task ci`
(and `task fuzz SECS=300` once a week). Anything CI does, `task ci` does
here; a check that should run in CI goes into a task first. CI runs `task ci`'s
two halves, `task ci:check` and `task ci:image`, as separate jobs (the image
job starts once the checks pass): one GitHub runner's disk (14 GB guaranteed)
doesn't hold the test builds and the image build together. `task ci:image`
also seeds the demo in its image the way Kubernetes runs it, with nothing
writable but `/data` (`task docker:test:demo`).

## Releases

Releases are made from this machine, from `main`, with
[semrel](https://www.semrel.io) (`.semrel.yaml`). It computes the next
version from the commit messages since the last release, so they follow
[Conventional Commits](https://www.conventionalcommits.org): `feat:` bumps
the minor version; `fix:`, `perf:`, `refactor:` and `build:` the patch
version; other types (`docs:`, `test:`, `ci:`, `chore:`, `style:`) don't
make a release on their own. A breaking change (`feat!:`, or
`BREAKING CHANGE:` in the body) bumps the major version: 1.4.2 → 2.0.0.
Before 1.0.0 it bumped the minor one (a `version_ceiling` in
`.semrel.yaml`, lifted for 1.0.0).

```sh
task tools:release      # once: semrel (needs Go); also needs jq, and gh signed in (or GITHUB_TOKEN)
task release:plugins    # once: semrel's plugins, pinned in .semrel.lock, into .semrel/
task release:check      # CI's checks here and the macOS ones on a Mac at once, then a preview of the next version and its notes
task release:logins     # every login the release needs (task release checks it first)
task release            # the logins, the same checks, then the release
```

`task release` first runs CI's checks on this machine and, at the same
time, the macOS ones on a Mac (`task ci:macos:dispatch`, below): every
Rust test on macOS, and the macOS files built as a snapshot. Nothing is
tagged, built or published unless both pass, so no release goes out with
macOS files that would need another release to fix. Then it tags the next
version (`v0.2.0`), pushes the tag, creates the GitHub Release with the
notes, and publishes it (`task
release:publish`, `scripts/release-publish.sh`) in three parts at once,
as none waits for another:

- both images for amd64 and arm64, `ghcr.io/coolapso/notekpr` and
  `ghcr.io/coolapso/notekpr-demo`, tagged `0.2.0` and `latest`; then the
  CLI and the desktop app (below: `release:clients`); then the desktop
  app's Flatpak in its repository (`release:flatpak:repo`, "The Flatpak
  repository"); then the `.deb` packages in theirs (`release:apt:repo`,
  "The apt repository"); then their COPR builds (`release:copr`), one after
  the other;
- the macOS files, on a remote Mac, or GitHub's macOS runner when
  it doesn't answer (`release:macos:dispatch`);
- the docs site (`task docs:deploy`, see "The docs site").

Last, once the CLI's files and the macOS ones are on the release, the
Homebrew formula and cask (`release:homebrew`, "Homebrew" below).

A step that fails stops only what comes after it in its own part. At the
end, it lists what isn't out as the tasks to run again, once fixed, on the
tagged commit; each can run on its own. Before anything starts,
`task release` (and `task release:publish`) checks every login the
release needs, without asking for any (`release:logins`,
`scripts/release-logins.sh`): GitHub, the images' registry (its password
from Infisical, so Infisical's sign-in too), the AUR's SSH key, the Flatpak
repository's bucket key and signing key, COPR's API token (it lasts 180
days), the Homebrew tap's token and Cloudflare's, for the docs site. One
that fails stops it there, saying how to sign in again. Without
commits that make a release it does nothing. It doesn't push `main`: push it as
usual. The working tree must be clean, untracked files included: GoReleaser
refuses to publish otherwise.

### The CLI's and the desktop app's packages

The server is released as images only; the CLI and the desktop app as
files and packages, made by [GoReleaser](https://goreleaser.com) (the free
one) from `.goreleaser.yaml`. GoReleaser runs in a build image
(`packaging/Dockerfile`), so Docker is all a machine needs — no rustup, no
cross compilers, no WebKitGTK. It is Ubuntu 22.04, the oldest system the
desktop app's packages are for: the app links against the system's
WebKitGTK and GTK, so it is built against the oldest it runs with (glibc
2.35, WebKitGTK 4.1), with plain cargo: for amd64 against the image's own,
for arm64 with Ubuntu's cross compiler against an arm64 Ubuntu 22.04's
(`/sysroot/arm64`, installed in an arm64 image that Docker emulates, as
the two architectures' development packages can't be installed side by
side). The CLI links nothing but glibc: zig and cargo-zigbuild build it for
both architectures and glibc 2.28, whatever the image's system. Windows
(x64) is the MSVC target, as Tauri wants, built by cargo-xwin with clang
and LLVM against Microsoft's C runtime and Windows SDK, which the image
downloads once (their versions pinned in the Dockerfile; building it
accepts Microsoft's license for them); the C runtime is linked in, so
nothing else needs installing on Windows. Also in it: Rust with the wasm32
target and the wasm-bindgen CLI the crates pin (the app has the web client
inside, built before it), rpmbuild for COPR's source RPMs and NSIS for the
Windows installers. `packaging/run.sh` runs a command in it, as your user, with
the checkout at `/src`; its builds stay in `target-release/`, and start
again from scratch when the image changed.

```sh
task build:clients      # everything into dist/clients, nothing published (a snapshot)
task test:packages      # then: install the CLI's .deb in Debian and .rpm in AlmaLinux 8, the app's
                        # .deb in Ubuntu 22.04 and Debian and .rpm in Fedora, and check them:
                        # amd64, and arm64 where Docker can emulate it (qemu-user, binfmt)
task test:srpm          # and: build both source RPMs in Fedora, as COPR does, install them, check them
                        # (their source is the last commit, as GoReleaser's source archive is)
task ci:clients         # all three, as CI runs them
task release:publish    # publish the release tagged at HEAD (task release does it): all of what follows
task release:clients    # the files and packages on the GitHub Release, the Flatpak files too, and the AUR's
task release:apt:repo   # the release's .deb packages into the apt repository (VERSION=x.y.z: another release's)
task test:apt:repo      # publishing them, and apt installing and updating, against a local S3 server in Docker
task release:copr       # the COPR builds (again: waits for those already started)
task copr:project       # once: create the COPR project
task build:macos        # on a Mac: the macOS files into dist/clients (a snapshot)
task ci:macos           # on a Mac: every Rust test, then build:macos
task ci:macos:dispatch  # ci:macos for this checkout as it is, on a remote Mac (or GitHub's macOS runner)
task release:macos:dispatch  # the macOS files for the release tag at HEAD, the same way (again: follows a build still going)
task release:homebrew   # the Homebrew formula and cask of that release, into the tap (TAG=v1.2.3: of another)
task test:homebrew      # the formula and the cask of the newest release, checked in Homebrew's image; the CLI installed from it
```

A release adds to the GitHub Release semrel made (its notes stay):

| File | What |
|---|---|
| `notekpr-cli_linux_{amd64,arm64}.tar.gz` | `notekpr` (glibc 2.28 or newer), completions, the systemd user unit |
| `notekpr-cli_{amd64,arm64}.deb`, `notekpr-cli_{x86_64,aarch64}.rpm` | the same as packages; the `.deb` files are also what the apt repository holds (below) |
| `notekpr-desktop_linux_{amd64,arm64}.tar.gz` | `notekpr-desktop` (glibc 2.35, WebKitGTK 4.1), its desktop entry and icons: what the AUR package installs |
| `notekpr-desktop_{amd64,arm64}.deb`, `notekpr-desktop_{x86_64,aarch64}.rpm` | the app as packages, which depend on the system's WebKitGTK, the tray's library and xdg-utils |
| `notekpr-desktop_{x86_64,aarch64}.flatpak` | the app's Flatpak as one file (`task release:flatpak`, below) |
| `notekpr-cli_windows_amd64_setup.exe` | the CLI's Windows installer: `notekpr.exe` for the current user, on their PATH |
| `notekpr-desktop_windows_amd64_setup.exe` | the app's Windows installer: `notekpr-desktop.exe` for the current user, in the Start menu, with WebView2 if missing |
| `notekpr-cli_darwin_arm64.tar.gz` | `notekpr` for macOS 14 or newer on Apple Silicon, and the completions |
| `notekpr-desktop_darwin_arm64.dmg` | the app for macOS 14 or newer on Apple Silicon: `notekpr.app` to drag into Applications |
| `notekpr-<v>.tar.gz` | the source, which COPR's source RPMs are made from |
| `notekpr_checksums.txt` | SHA-256 of all of them but the macOS files |
| `notekpr_macos_checksums.txt` | SHA-256 of the macOS files |

The names have no version (but the source's), so that
`https://github.com/coolapso/notekpr/releases/latest/download/<name>` is
always the newest release's file: the website's downloads and the install
tables in cli.md and desktop.md link there. Renaming one breaks those
links. (Up to 0.19.2 the names had the version:
`notekpr-cli_0.19.2_amd64.deb`.) The AUR packages download them under
names of their own, with the version, as makepkg needs.

and publishes the AUR packages `notekpr-cli-bin` and `notekpr-desktop-bin`.
The desktop app's desktop entry is `packaging/desktop/md.notekpr.Notekpr.desktop`,
named after the app's identifier, which is the window's app id too (desktops
match them); its icons are `crates/desktop/icons` and the favicon. It is pushed with the
SSH key your own ssh uses for `aur.archlinux.org` (`AUR_KEY_FILE` to choose
another), in CI (`$CI` set) with the `aur` secret in Infisical; the key's
contents in `AUR_KEY` take precedence over both
(`scripts/release-clients.sh`). The key must have no passphrase.

GoReleaser has no pipe for Windows installers (the paid one does): each
Windows build's hook runs `makensis` on its script in `packaging/windows`
(`common.nsh` says what both do), into `dist/clients`, and the release
takes them as extra files. They install for the current user, without
administrator rights, under `%LOCALAPPDATA%\Programs`, uninstall from
*Installed apps* and run silently with `/S`; installing the app over a
running one has it quit first (`notekpr-desktop --quit`). Nothing tests
them on Windows yet: try one on Windows after changing them (installing,
over an older one, uninstalling). They aren't signed (#33).

The macOS files can't come from the image: macOS builds need Apple's own
tools (its SDK, `codesign`, `hdiutil`), which run on Macs only, and
Apple's licence allows them there only. `task build:macos` makes them on a
Mac (Apple Silicon; Rust with the wasm32 target and the wasm-bindgen CLI,
as for the web client): the web client, then the CLI and the app for
`aarch64-apple-darwin` (macOS 14 or newer, as each account's window
storage needs: `MACOSX_DEPLOYMENT_TARGET`, and the same in
`packaging/macos/Info.plist`), then
`packaging/macos/package.sh` puts the app in `notekpr.app` with its
Info.plist and icon (`crates/desktop/icons/icon.icns`, from
`scripts/logo.py`), signs it ad hoc, and makes the disk image and the
CLI's archive. For a release, `release:publish` has a Mac do it while the
rest goes out: `task release:macos:dispatch` (`scripts/macos-dispatch.sh`)
has it run `task release:macos`, which attaches the two files to the
release with their checksums (`notekpr_macos_checksums.txt`: GoReleaser's
list stays as it is), and waits for it.

- On a remote Mac when it answers over SSH (`MAC_HOST`, an SSH
  destination, `mac01` by default): `scripts/macos-build.sh`, sent there,
  builds in a clone of its own (`~/notekpr-builds/notekpr`, never one
  someone works in; the release's tag fetched from GitHub) with the Rust
  and the wasm-bindgen CLI the commit pins, installed beside the Mac's
  own. The build runs
  detached, its log in `~/notekpr-builds/logs`: a lost connection or
  Ctrl+C stops only the following, and run again while the build is
  going, the task follows it instead of starting another. The Mac needs this machine's SSH key, and
  git, go-task, rustup and, for releases, gh signed in, on the PATH
  commands run over SSH get (`~/.zshenv`). A build that fails there is
  reported, not sent to GitHub: fix it and run the task again.
- Otherwise on GitHub's macOS runner (`MAC_HOST=github` sends it there at
  once): the task starts `.github/workflows/macos.yml` for the tag, which
  installs the tools and runs the same task, and waits for the run (run
  again while it is going, it waits for that one instead).

`task ci:macos:dispatch` does the same with `task ci:macos`: every Rust
test on macOS, then the files as a snapshot (on the Mac in that clone's
`dist/clients`; GitHub's run keeps them for two weeks); nothing is
published. It checks this checkout as it is, uncommitted changes and new
files included, which makes it the way to try a change on macOS while
working on it: the files become a commit of their own, made with a
temporary index (the checkout, its index and its history stay as they
are), which `git push` sends over SSH to the Mac's clone
(`refs/checks/latest`), so nothing goes to GitHub. GitHub's runner can
only check a branch as it is on GitHub: without the Mac, there must be no
uncommitted changes and the branch must be pushed. `task release:check`,
and so `task release`, runs it beside CI's checks. The macOS files
aren't signed with an Apple Developer ID or notarized (#33), so macOS asks
people to allow the app once (*Privacy & Security → Open Anyway*), and the
CLI runs only when downloaded with curl, not a browser.

After GoReleaser, COPR builds the CLI and the desktop app for Fedora in
`coolapso/notekpr` (both architectures), and the release waits for its
builds (Ctrl+C stops waiting, not the builds). GoReleaser has no pipe for
COPR: `task release:copr` (`scripts/release-copr.sh`) downloads the
source archive GoReleaser put on the release, `packaging/rpm/srpm.sh` makes a source RPM for each spec in
`packaging/rpm` with it (`notekpr-cli-<v>-1.src.rpm` and
`notekpr-desktop-<v>-1.src.rpm` in `dist/copr/<v>`), and `copr-cli`
uploads them. It keeps the builds' numbers in `dist/copr/<v>/builds`: run
again (waiting for them failed, or a build did), it waits for those
already started and starts again only the ones that failed.
COPR builds them with each Fedora release's own Rust (at least
`Cargo.toml`'s `rust-version`; for the desktop app, `crates/diagram`'s if
that is higher); cargo fetches the crates `Cargo.lock` pins and the
app's build installs the wasm-bindgen CLI, so the builds have internet
access. `copr-cli` runs on
the machine releasing (Arch: `copr-cli`; elsewhere `task tools:copr`
installs it with pipx, as CI does) with its configuration from
https://copr.fedorainfracloud.org/api/ (signed in with a Fedora account;
the token in it lasts 180 days) saved as `~/.config/copr`, in CI with the
`copr` secret in Infisical; `COPR_CONFIG` holding the configuration takes
precedence over both. `task release` checks that copr-cli and its
configuration are there before it releases anything.
`task copr:project` creates the project, once: every Fedora release and
rawhide, amd64 and arm64; COPR adds each new release when Fedora branches
it.

**Homebrew.** The CLI is a formula and the desktop app a cask in a tap,
https://github.com/coolapso/homebrew-tap (`brew install
coolapso/tap/notekpr-cli`, `brew install --cask
coolapso/tap/notekpr-desktop`). Both install the release's own files: the
formula the CLI's archives (macOS on Apple Silicon; Linux, amd64 and
arm64), the cask the disk image. The macOS files aren't GoReleaser's, so
its Homebrew pipe can't make them: `packaging/homebrew` holds them as
templates, which `generate.sh` fills in with the version and the files'
SHA-256 sums from the release's two checksum lists. `task
release:homebrew` (`scripts/release-homebrew.sh`) does that for the
release tagged at HEAD (`TAG=v1.2.3`: for that one) and pushes them to the
tap as one commit; run again, it changes nothing. It pushes with a GitHub
token that may write to the tap: the `homebrew_tap` secret in Infisical
(`HOMEBREW_TAP_TOKEN` in the environment takes precedence), which git is
given for that push only. The app isn't signed with an Apple Developer ID
(#33), so the cask takes macOS's quarantine mark off it once installed,
for it to open without *Open Anyway*. `task test:homebrew`
(`scripts/test-homebrew.sh`) makes both for a release that is out and, in
Homebrew's image, runs `brew style` and `brew audit` on them and installs
and tests the CLI from the formula. The cask installs on macOS only: after
changing it, try `brew install --cask coolapso/tap/notekpr-desktop` on a
Mac.

If publishing fails halfway, fix it and run the tasks `task
release:publish` listed at its end, on the tagged commit (the working tree
clean): `task release:clients` builds again and replaces the files
already on the release, `task release:macos:dispatch` the macOS ones.
Snapshots are named like the images' versions
(`0.2.0-3-gabc1234`).

Between releases, `task docker:push` and `task docker:push:demo` push an
image tagged `latest` and with the version `git describe` gives after
fetching the tags: `0.2.0` on a release, `0.2.0-3-gabc1234` three commits
after it, with `-dev` appended when there are uncommitted changes.
`VERSION=x.y.z` sets it instead. The image's
`org.opencontainers.image.version` label carries it too.

`VERSION=x.y.z` chooses the version instead (semrel's `--next-version`).
The first release is `task release VERSION=0.1.0`: the history before it
predates Conventional Commits, so `task release:check` lints commit
messages only once a release tag exists.

The version is also baked into what the image holds: the server
(`--version`, `/info`, the start-up log, the admin page and
`/admin/stats`), the CLI (`--version`, its requests) and the web app
(Settings → Account, its requests). The Dockerfile hands its `VERSION`
build argument to the builds as `NOTEKPR_VERSION` (GoReleaser sets it for
the CLI's and the desktop app's builds, and the app's web client), which `crates/core` reads at compile time
(`notekpr_core::VERSION`; Cargo rebuilds when it changes). Without it — `task dev`, `cargo build`, `task docker:build` —
everything says `dev`. The crates' own versions in `Cargo.toml` aren't
used for this and stay `0.1.0`.

Installed apps (the CLI now, desktop and phone apps later) keep running
for months. A release that stops working with older apps — say it changes
what they must understand — raises `OLDEST_APP_VERSION` in
`crates/server/src/apps.rs` to the first version that works with it: older
apps are then told to update instead of misbehaving
([protocol.md §11](protocol.md#11-older-apps)). Development builds are never
refused, and a server built from `main` takes apps built from `main` too
(say `0.16.1-27-gabc1234` while it needs 0.17.0): packages and images made
between releases work with each other.

### The Flatpak

The desktop app is also a Flatpak, `md.notekpr.Notekpr`, for x86_64 and
arm64: each release puts it in a Flatpak repository of our own, which
installs take their updates from ("The Flatpak repository", below), and
carries it as one file for each architecture too. It isn't on Flathub.

Nothing is compiled for it. `packaging/flatpak/build.sh` packs the programs
the release build already made for the packages (`dist/clients`: GoReleaser's,
built against Ubuntu 22.04's WebKitGTK and GTK, which the newer ones in
GNOME's runtime take the place of), in seconds, with no runtime or SDK
installed:

- the app, its desktop entry, its icons and the licences;
- the tray's library, which GNOME's runtime lacks: Ubuntu 22.04's own
  packages, unchanged, with the libraries they need and their licences
  (`packaging/flatpak/tray-libs.sh` takes them out of the clients' build
  image while GoReleaser builds, arm64's from `/sysroot/arm64`, into
  `target-release/flatpak-libs`);
- its page in app stores, `packaging/desktop/md.notekpr.Notekpr.metainfo.xml`
  (AppStream; the pictures are `packaging/screenshots`: `task docs:shots --
  --only store-note,store-drawing,store-graph` takes them again), also as
  the catalogue the repository gathers for software centres
  (`appstreamcli compose`);
- what the app may do in its sandbox (`flatpak build-finish`'s arguments in
  `build.sh`).

The GNOME runtime it runs in is the Taskfile's `FLATPAK_GNOME`. Moving to a
newer one: change it, `task flatpak:deps`, then `task build:flatpak` and
`task test:flatpak`, which runs the app in it.

```sh
task build:flatpak         # pack dist/clients' build into target-release/flatpak (after build:clients)
task flatpak:deps          # once, and to update: GNOME's runtime for x86_64 and arm64, which test:flatpak runs the app in (for your user)
task test:flatpak          # what both hold, then each one's --version and that every library is there (arm64 emulated)
task release:flatpak       # the Flatpak files for the release tagged at HEAD (release:clients does it)
task release:flatpak:repo  # those builds into the Flatpak repository (task release does it)
task test:flatpak:repo     # publishing, installing and updating, against a local S3 server in Docker
```

`task ci` runs none of them (CI's machines have no Flatpak): run
`build:flatpak` and `test:flatpak` after changing the packing, a library
the app links against or the runtime. Nothing gets installed; to try a
build, install it for your user from the repository's folder, `flatpak
install --user ./target-release/flatpak/repo md.notekpr.Notekpr` (the `./`
makes it a folder: without it, flatpak looks for an app of that name on
Flathub), then `flatpak run md.notekpr.Notekpr` (`flatpak uninstall --user
md.notekpr.Notekpr` takes it away again).

**On the GitHub Release.** `release:clients` first has GoReleaser build the
desktop app's programs alone (`goreleaser build`), packs them
(`release:flatpak`) on the branch apps are installed from (`stable`), and
makes one file of each, `notekpr-desktop_<arch>.flatpak` (`flatpak
build-bundle`, which names Flathub for GNOME's runtime, and our repository
with its key for the app's updates). GoReleaser's release then finds the
programs built, attaches the files and lists them in the checksums. Not
GoReleaser's own Flatpaks: they hold the binary only, without the tray's
library, the desktop entry, the icons or the store page.

**The Flatpak repository.** `https://flatpak.notekpr.md` is a Flatpak
repository with one app, which `release:flatpak:repo`
(`scripts/release-flatpak-repo.sh`) publishes each release to, after
`release:clients` built it. It is static files: a bucket in Cloudflare R2,
served at that address through Cloudflare's cache (notekpr-cloud's
`infrastructure/README.md`, "The Flatpak repository", says how both are set
up; the Taskfile's `FLATPAK_*` name them). Publishing:

1. downloads the repository as it is in the bucket (kept in
   `target-release/flatpak-repo`, so the next time only what changed), or
   starts one if the bucket is empty: the bucket is what counts, never the
   copy here;
2. adds the release's build to it, signed (nothing, if it is there
   already), and has Flatpak write the rest: the store page software centres
   show (AppStream), deltas from the versions before, so an update
   downloads only what changed, and the signed summary; versions older than
   the last three before it are pruned;
3. uploads what never changes (`objects/`, `deltas/`), then what names
   those files, the summary last, then deletes what was pruned: nobody is
   told of a file that isn't there yet, or any more. Each file says how long
   the cache may keep it (`Cache-Control`): a year for the first kind, five
   minutes for the rest, so a release shows everywhere within five minutes
   and nothing needs purging;
4. writes the two files people use, at the bucket's root:
   `notekpr.flatpakrepo` (adds the repository) and
   `md.notekpr.Notekpr.flatpakref` (installs the app from it, naming Flathub
   for GNOME's runtime); and the front page someone sees who opens the
   address in a browser, `packaging/flatpak/index.html` (hand-written, one
   file, nothing loaded from elsewhere) with the signing key's fingerprint
   filled in. `task flatpak:page` uploads the page alone, for a change to it
   between releases.

Run again, it uploads only what is missing. Its secrets come from the
environment or, when not set there, from Infisical, read when it starts and
given to that process only. They are notekpr's own, so they are in notekpr's
project there (`NOTEKPR_INFISICAL_PROJECT_ID` in the Taskfile), environment
`prod` (`scripts/notekpr-secret.sh`), not with the secrets every release
shares:

| Infisical (`prod`) | Environment | What |
|---|---|---|
| `/cloudflare/R2_ACCESS_KEY_ID`, `/cloudflare/R2_SECRET_ACCESS_KEY` | `REPO_ACCESS_KEY`, `REPO_SECRET_KEY` | An R2 API token's S3 key, which may read and write objects in that bucket (made in Cloudflare's dashboard, as notekpr-cloud's README says) |
| `/cloudflare/R2_ENDPOINT` | `REPO_S3_ENDPOINT` | The bucket's S3 endpoint (`https://<account id>.eu.r2.cloudflarestorage.com`), kept there because it names the account |
| `/flatpak/GPG_KEY` | `FLATPAK_GPG_KEY` | The repository's signing key (GPG, private half, armoured), which `task flatpak:key` made |

**The signing key.** Every commit and the summary are signed, and installs
refuse anything that isn't signed with the key they got with the
repository. `task flatpak:key` (`scripts/repo-key.sh`) made it, once: an
RSA 4096 key with no passphrase (a release can't ask for one) and no expiry
(an expired key would stop everyone's updates), its private half put
straight into Infisical from a keyring in memory, its public half committed
as `packaging/flatpak/notekpr.gpg`, which the two files above and the
release's `.flatpak` carry. Publishing imports the private half into a
keyring in memory (`XDG_RUNTIME_DIR`), removed when it ends, and stops if
it isn't the key the committed public half belongs to. The key can't be
replaced without everyone adding the repository again, which is why
`flatpak:key` refuses to make a second one: keep Infisical's copy safe, and
a copy of it somewhere else.

`task test:flatpak:repo` (`scripts/test-flatpak-repo.sh`) runs all of it
against a local Garage, an S3-compatible server, in Docker, with a small
stand-in app for both architectures and a key of its own: publish, add the repository and install
from it as anyone would (into a Flatpak folder of the test's own), publish
the same again (nothing new), publish a change from a computer without the
copy and update to it, check what the cache is told, and that a key other
than the published one is refused. It needs Docker, so `task ci` doesn't
run it: run it after changing the script.

### The apt repository

`https://apt.notekpr.md` is an apt repository with the CLI's and the desktop
app's `.deb` packages, for amd64 and arm64, which `release:apt:repo`
(`scripts/release-apt-repo.sh`) publishes each release to, after
`release:clients` put them on the GitHub Release. Fedora has COPR; there is
no rpm repository. Like the Flatpak repository it is static files in a
Cloudflare R2 bucket behind Cloudflare's cache, with the same bucket key
and endpoint (the table above; the Taskfile's `APT_*` name the rest), and a
signing key of its own. One suite, `stable`, with one component, `main`,
for every Debian and Ubuntu: the packages are the same for all of them.
Publishing:

1. downloads the release's `.deb` files from GitHub (the files people
   download there and the ones apt brings are the same), and the repository
   as it is in the bucket (kept in `target-release/apt-repo`): the bucket is
   what counts, never the copy here;
2. adds the packages to the pool under the names apt expects
   (`pool/main/n/notekpr-cli/notekpr-cli_1.4.2_amd64.deb`), drops versions
   older than the last three before the newest, and writes what apt reads
   again from what the pool holds (`scripts/apt-index.py`, which needs none
   of Debian's tools): each architecture's `Packages`, plain and compressed,
   and `Release`, which names them by checksum. A package that is published
   already stays as it is, even if this build of it differs: caches hold it
   for good under that name;
3. signs `Release`, both ways apt looks for (`InRelease`, `Release.gpg`),
   only when it changed: publishing twice changes nothing;
4. uploads what never changes (the pool, and the indexes under `by-hash/`,
   named after their contents), then what names those files, the signed
   `Release` last, then deletes what was pruned. `Cache-Control` is a year
   for the first kind and five minutes for the rest. apt asks for an index
   by the hash its `Release` gives (`Acquire-By-Hash`), so a `Release` the
   cache still holds from before finds the index it was made with: those
   copies are a few kB a release and stay;
5. writes the two files people add the repository with, at the bucket's
   root: `notekpr.gpg` (the signing key's public half) and
   `notekpr.sources` (where the repository is, and that this key signs it);
   and the front page, `packaging/apt/index.html`, with the key's
   fingerprint filled in (`task apt:page` uploads it alone).

Its signing key is `/apt/GPG_KEY` in notekpr's Infisical project
(`APT_GPG_KEY` in the environment wins), made once by `task apt:key` the way
the Flatpak repository's was (`scripts/repo-key.sh` makes both), its public
half committed as `packaging/apt/notekpr.gpg`. People's computers keep that
key in `/etc/apt/keyrings`: it can't be replaced without everyone fetching
the new one, so keep Infisical's copy safe, and a copy of it somewhere else.

`task test:apt:repo` (`scripts/test-apt-repo.sh`) runs all of it against a
local Garage in Docker, with small stand-in packages and a key of its own:
publish, add the repository in Debian and in Ubuntu 22.04 the way the docs
say and install from it with apt, publish the same again (nothing is signed
again), publish a newer version from a computer without the copy and
upgrade to it, publish a version that is out already built again (the
published one stays), and check that another version than the release's
and a key other than the published one are refused, what the cache is told,
and that old versions are pruned. It needs Docker, so `task ci` doesn't run
it: run it after changing the scripts.

## Logo and icon

`docs/assets/` holds the logo and the icon, as SVG and PNG with transparent
backgrounds:

| File | What |
|---|---|
| `logo.svg`, `logo.png` | the name, for light backgrounds |
| `logo-dark.svg`, `logo-dark.png` | the same for dark backgrounds |
| `icon.svg`, `icon.png` | the icon alone (512×512): avatars, thumbnails |

The README shows the logo for GitHub's theme with a `<picture>` element.

The logo is "notekpr" in [Fira Code](https://github.com/tonsky/FiraCode)
SemiBold, with the icon's diamond ring as the "o"; the letters are stored as
outlines, so it looks the same without the font. `scripts/logo.py` draws it —
its sizes, spacing and colours are at its top — and writes all six files,
and the web app's icons for home screens (below):

```sh
python3 scripts/logo.py path/to/FiraCode-SemiBold.ttf
```

It needs fontTools (`python-fonttools`, or `pip install fonttools`),
`rsvg-convert` (librsvg) and the font, which isn't in the repository:
`ttf/FiraCode-SemiBold.ttf` in the zip of a
[Fira Code release](https://github.com/tonsky/FiraCode/releases) (the logo
was made with 6.2). None of it is part of the build, `task setup` or CI: run
it by hand when the logo or the icon changes, and commit what it writes.

The icon is the favicon, `crates/web/static/favicon.svg`. The website (the
notekpr-cloud repository) has a copy in `site/favicon.svg` and, drawn in the
theme's colours, in the header of each page. The docs site uses the favicon
as it is and draws the icon in its theme's colours from
`docs/site/assets/icon.svg`. Change them together, then run
`scripts/logo.py` for `icon.svg`, `icon.png`, the web app's icons and the
desktop app's (`crates/desktop/icons/`: the window's, the packages' and the
tray's).

The web app can be added to a phone's home screen, as an app of its own
(`crates/web/static/manifest.webmanifest`). Its icons there are PNGs made
from the favicon, in `crates/web/static/`: `icon-192.png` and `icon-512.png`
as the favicon is, and `apple-touch-icon.png` (iPhones) and
`icon-maskable.png` (Android) filling the whole square, since phones cut
their own shape out of it. Its name there is the manifest's `short_name`.
A phone's sign-in screen offers to add it (`crates/web/src/homescreen.rs`):
Android's browsers announce that it can be added with a
`beforeinstallprompt` event, which `boot.js` keeps (it may come before the
app has loaded) and the offer's button turns into the browser's own
dialog. No service worker is needed for that (Chromium 156). iPhones have
no such event: the offer shows the steps.

A link to a server shared in a chat or on a social network shows a preview:
the Open Graph tags in `crates/web/static/index.html` and their picture,
`crates/web/static/social.png` (1200×630). Previews want whole addresses,
which only the server knows, so it puts its public URL in front of each
`content="/…"` in the page as it serves it (`crates/server/src/page.rs`).
The picture is drawn from `scripts/social-card.html`, the website's card
without its pitch for the hosted service (the notekpr-cloud repository
has the original): change it with the website's, then render it with
`task web:card` (headless Chromium, then optipng) and look at it. Keep it
a PNG under 300 KB (WhatsApp skips bigger ones), with large text: it is
often shown at a third of its size.

## The docs site

The docs in `docs/` are also a website, [docs.notekpr.md](https://docs.notekpr.md)
(live since 2026-11-07): [Hugo](https://gohugo.io) with the
[Dockleaf](https://github.com/coolapso/hugo-theme-dockleaf) theme, in its
`notekpr` look. The docs stay where they are and as GitHub shows them;
`docs/site` only presents them:

| File | What |
|---|---|
| `data/docs.yaml` | the sections and their pages, in order: the doc each page shows, its name in the sidebar, a line about it |
| `content/_content.gotmpl` | a page for each doc listed; the doc's `# ` heading is its title |
| `content/_index.md` | the home page |
| `layouts/_markup/render-link.html` | links between docs (`cli.md#…`) go to their pages, links into the repository (`../deploy/`) to GitHub |
| `layouts/_markup/render-image.html` | pictures from `docs/assets` (`assets/guide/…`), which the site serves at `/assets/` |
| `hugo.toml` | the site: its menus, footer, and where the docs and the favicon come from |
| `themes/dockleaf/` | a copy of Dockleaf (see its `NOTEKPR.md`) |

```sh
task docs:serve                            # preview on http://localhost:8091, updated as you edit docs/*.md
task docs:check                            # build it and check every link and #anchor (task ci does)
task docs:build                            # the site as it is published, in dist/docs
task docs:theme DOCKLEAF=~/Dev/dockleaf    # copy a newer Dockleaf in (REF=… for a tag or commit)
task docs:shots                            # take the user guide's screenshots again (below)
task docs:deploy                           # check it, build it and publish it on Cloudflare Pages
```

Write the docs for GitHub, as before: relative links to other docs and into
the repository, and no HTML (the site leaves it out, and `task docs:check`
says where). A new doc goes into `data/docs.yaml`: the site doesn't build
while a doc is missing from it, except the examples to copy
(`*.example.md`), which stay on GitHub. The look belongs to Dockleaf:
change it there, check both its themes (`task test` there), then copy it
in.

The website, notekpr.md (the private notekpr-cloud repository), links to
the docs site's pages and headings (`/self-host/operations/#examples`). A
doc that moves (its section or slug in `data/docs.yaml`) or a heading that
is renamed changes those links too, in the same go.

`task docs:deploy` publishes the site with [wrangler](https://developers.cloudflare.com/workers/wrangler/),
Cloudflare's command line (Arch: `wrangler`), signed in once with `wrangler
login` (or with `CLOUDFLARE_API_TOKEN` in the environment), to the Pages
project `notekpr-docs`. From `main` it is the site itself; from another
branch, a preview at its own address. The first deploy creates the project
and asks for its production branch: `main`. Every release publishes it,
beside the images and packages (`task release`); between releases, `task docs:deploy` from
`main` publishes the docs as they are.

## Feature lists and the website

Every user-facing feature is listed in [features.md](features.md) (all of
them, with their shortcuts) and, for the headline ones, in the README's
Features. A change that adds or changes a feature updates them in the same
go, and removes what no longer exists.

The user guide shows people who only use the app how to use it, in plain
words: [getting-started.md](getting-started.md) (finding your way, vaults,
sharing, devices), [writing.md](writing.md) (what to type for each kind of
formatting, math, diagrams) and [drawings.md](drawings.md). It doesn't
list everything — that's features.md — but what it says must stay true: a
change to something it describes (a button's name or place, a shortcut,
what to type) updates it in the same go, and a new feature someone would
look for there gets a few lines.

Its pictures (`docs/assets/guide/*.webp`) come from
`scripts/guide-shots.py`: `task docs:shots` seeds a demo of its own in a
temporary folder, adds the examples the guide shows (a vault *Guide*,
through the CLI: the script's `EXAMPLES`), and takes each picture in
headless Chromium as alice — a part of the app, cropped, some with
numbered markers the guide explains. Chromium also crops and encodes them
(WebP, twice their CSS size), so it needs only Python's standard library,
chromium and chromedriver. When the app changes what a picture shows (a
button, a menu, the demo's notes), take them again (`-- --only gs-app,…`
for some; `-- --data DIR` keeps the demo, for faster runs), look at every
one that changed, and keep the guide's numbered lists in step with the
markers. An example in the guide and in `EXAMPLES` say the same.

The website, notekpr.md, is no longer in this repository: since 2026-11-07
it lives in the private notekpr-cloud repository (`site/`), next to the
hosted service it sells. Its feature pages follow these lists —
`site/features.html`, "In the box" on `site/index.html`, and what
`site/compare.html` says notekpr lacks — so a new feature goes there too,
as that repository's AGENTS.md says (a separate commit there).

## Math, chemistry and diagrams

Notes show LaTeX math, chemistry and Mermaid diagrams, in the editor and
the reading view, as Obsidian and GitHub write them. None of it uses
JavaScript; the choices below were made on 2026-11-09, with what was
measured then.

### Math

`$…$` and `$$…$$` (and `$$` blocks over several lines) are found by
`crates/editor/src/math.rs`, by the rules pulldown-cmark (the reading view's
parser) follows, so the two views agree on what is math (`$5 and $10` is
not). [math-core](https://github.com/tmke8/math-core) (MIT, ≈80 KB of the
app, compressed) turns the LaTeX into MathML Core, which browsers lay out
themselves. Two things of math-core's come with it: its `mathmlfixes.css`
(in `style.css`, which its MathML expects) and the copy of Noto Sans Math
it patches for Chromium and Safari (`static/fonts/NotoSansMath`, 290 KB,
downloaded the first time math shows): the same look on every system,
sans-serif like the app. Upgrading math-core, compare both with its new
tag. Chromium doesn't stretch an arrow under a long label
(`\xrightarrow{…}`, mhchem's `->[…]`) yet; Firefox and Safari do. Its
output is escaped by construction (`\text{<b>}` is text), but it recurses:
a formula nested past `MAX_DEPTH` is refused before it gets there, because
a stack overflow in WebAssembly ends the app (math-core overflows the
browser's 1 MiB stack at about 380 levels of `\frac{…}`). pulldown-latex
was the other candidate: the same output, but it mis-escapes `\ ` and says
it isn't ready for production.

Chemistry (`\ce{2H2 + O2 -> 2H2O}`, units with `\pu{…}`) is mhchem's
notation. `crates/mhchem` is a port of [mhchemParser](https://github.com/mhchem/mhchemParser)
4.2.2 (Apache-2.0, like the crate; its tests are the upstream ones). Its TeX
is written for MathJax; `for_math_core` in `math.rs` turns what math-core
can't draw (`\smash`, `\llap`, `\raise`, the dashed bonds, the long
equilibrium arrows) into the closest it can. To upgrade mhchem, port the
upstream diff and its new test cases.

### Diagrams (Mermaid)

A ```` ```mermaid ```` block is drawn by
[merman](https://github.com/Latias94/merman), a Rust implementation of
Mermaid (MIT or Apache-2.0), pinned exactly: it is an alpha.

| Measured on 2026-11-09 | merman 0.10.0-alpha.2 (chosen) | mermaid-rs-renderer 0.3.1 |
|---|---|---|
| Looks | Mermaid's own (follows Mermaid 12, checked against it); Zed uses it | its own, close to Mermaid's |
| Size in the browser, compressed | 3.8 MB (every diagram type, Cytoscape layout) | 0.6 MB |
| Text | measured by a callback: the browser's canvas, in the app's font | fontdb, which has no fonts in a browser |
| Untrusted diagrams | Mermaid's strict security level, sanitized labels, bounded work and output (its resource policy) | nothing documented |
| Upgrades | its API changes from alpha to alpha | an early 0.x |

mermaid.js itself is JavaScript, so it was never an option; mermaid-svg,
ferrigura and flowmaid were too new or GPL. Being bigger than the whole
app (2.3 MB), merman isn't part of it:

* `crates/diagram` is a WebAssembly module of its own,
  `pkg/notekpr_diagram*`, built by `scripts/build-web.sh` with the app —
  always optimized (`DIAGRAM_PROFILE`, `wasm-release` by default):
  unoptimized it is far bigger and slow, and cargo keeps the build.
* It is a cargo workspace of its own too, with its own `Cargo.lock` (its
  Rust is 1.95, merman's). merman turns on serde_json's `preserve_order`
  and `float_roundtrip`; in the root workspace, every `--workspace` build
  (`task test`) would build the rest of notekpr with them, and its tests
  would check a JSON the shipped binaries don't write (a drawing's export
  test caught it). The Taskfile's `fmt`, `lint`, `test` and `audit` reach
  it with `--manifest-path`. Three of merman's dependencies (cssparser,
  cssparser-macros, dtoa-short) are MPL-2.0, allowed for them alone in
  `deny.toml`.
* The app loads it the first time a note shows a diagram:
  `notekprDiagrams` in `crates/web/static/boot.js` imports it,
  `crates/web/src/diagrams.rs` keeps it and the last 64 drawings, and shows
  the note again once it has loaded (`content_rev`). Until then a diagram
  says it is being drawn. A browser that never sees a diagram never
  downloads it; offline use keeps it once used (`sw.js`).
* Between the two is one function, `render(code, dark, font, id)`: the
  SVG, or a thrown string saying why not. Keep it stable — a tab still
  running an older app loads the new module after the server is upgraded.
* It has its own memory and stack: if it crashes (a panic, a stack
  overflow), the app gets an exception rather than dying with it, and
  loads a fresh copy (three times at most).
* `render` sets Mermaid's `strict` security level and its `secure` list,
  so no `%%{init: …}%%` can loosen it; takes ids and `data-*` attributes
  out of labels (`SANITIZER`: the app finds its own elements by them,
  `data-note`, `data-task`, …); measures text with a canvas; and turns
  links into new-tab links to web and mail addresses only. Its tests
  (`cargo test --manifest-path crates/diagram/Cargo.toml`) feed it hostile
  diagrams. The app's Content-Security-Policy runs no inline script and
  loads no outside image, whatever an SVG holds.
* Obsidian's links to notes (`class A internal-link`) are Mermaid classes:
  merman puts `internal-link` on the box's `<g class="node …">`, and a
  click on such a box opens the note its label (`.nodeLabel`) names —
  `diagram_note_link` in `crates/editor/src/view/dom.rs`, which the
  editor and the reading views call. Inside a diagram, the views follow
  nothing else but its `<a href>`. A test in `crates/diagram` checks merman
  still writes boxes that way.
* In the editor, a diagram is a code block whose closing fence shows the
  drawing (`Preview::Diagram`, from `Host::diagram`); the reading view asks
  `render::Ctx::diagram`.

The default layouts are Dagre's and Cytoscape's (MIT); ELK, merman's other
one, is EPL-2.0 and left out, as is math in labels. merman's code derives
from Mermaid, Dagre, Cytoscape, d3, DOMPurify and others (MIT, ISC,
Apache-2.0): its [THIRD_PARTY_NOTICES.md](https://github.com/Latias94/merman/blob/main/THIRD_PARTY_NOTICES.md),
scope `rust-render-base` plus `cytoscape`, lists them.

**Upgrading merman.** Read its changelog and upgrade guide, raise the exact
version in `crates/diagram/Cargo.toml`, then: `cargo test
--manifest-path crates/diagram/Cargo.toml`, `task test:e2e -- -k diagram`, the size (`ls -la
dist/web/pkg` after `task build:web`), and the demo's *Diagrams* note in
both themes.

**Replacing it**, if it causes trouble: only `crates/diagram` knows merman.
Another renderer goes behind the same `render` (keep its tests, the hostile
ones above all). mermaid-rs-renderer is the obvious one: `render_with_options`
with a theme for dark mode; its text measurement in the browser needs
checking first. A renderer small enough to be part of the app could drop
the separate module: call it from `diagrams.rs` directly and remove the
loader in `boot.js`, the `sw.js` entry and the step in `build-web.sh`.

## Emoji

The emoji the web app offers as icons are a table,
`crates/web/src/emoji/table.rs`, written by `scripts/emoji.py` (Python
standard library) from Unicode's `emoji-test.txt` — every emoji in its
group and order, without the skin-tone variants — and CLDR's English
keywords to find them by. The versions it reads are at its top; so is the
newest emoji version offered (`NEWEST`): newer emoji show as empty boxes on
many systems for a year or two after they come out (any emoji can still be
pasted into the picker). When Unicode releases a new version (each
September, CLDR's release after it), raise them, run it and commit the
table:

```sh
python3 scripts/emoji.py
```

## Conventions

* Anything that touches keys or ciphertext formats lives in `crates/core`
  and has unit tests. Clients never hand-roll crypto.
* The server must never need plaintext; if a feature seems to require it, it
  belongs in a client.
* Never log tokens, query strings, note content, names or paths.
* Keep the protocol additive; bump `/api/v1` only for breaking changes.
* Formatting-only commits go into `.git-blame-ignore-revs`; enable it once
  with `git config blame.ignoreRevsFile .git-blame-ignore-revs`.
