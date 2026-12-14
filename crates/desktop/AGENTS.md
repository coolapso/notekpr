# crates/desktop: rules

Rules for changing the desktop app (Tauri 2 around crates/web). They come on
top of the root [AGENTS.md](../../AGENTS.md), whose hard rules hold here too;
breaking one of these is a bug, even if everything compiles and tests pass.

- The window runs the web client (`crates/web`, `desktop.rs` knows it's
  there): fix the web client, not around it. It never loads anything but the
  app's own files; links go to the default browser (`links.rs`).
- Treat the window as untrusted (an XSS through a note): every IPC command
  must be safe under someone else's script. Files only through the system's
  picker (the window gets a number, never names a path); a new server and a
  Markdown folder only after a yes in a system dialog (switching between
  the accounts already added doesn't ask). Taking over the folder the CLI
  keeps for the same person (`from_cli.rs`) is the one thing done outside
  folders picked: after a yes too. A new command
  goes into `build.rs` and `capabilities/main.json`, nowhere else.
- The account secret never crosses IPC: the folder gets the device key and
  the pinned account key, and unwraps the secret itself
  (`notekpr_cli::account::adopt`).
- The window's storage and the Markdown folder's profile are per account
  (`paths.rs`): never let one server's session reach another. The app
  never changes account on a server's word, only when the person picks
  one.
- A Markdown folder (the app's or the CLI's) is touched only once it is
  taken (`notekpr_cli::folder_claim`): every sync starts through
  `Mirror::with_options` or `Mirror::with_claim`, and anything that
  changes the folder before that (`setup` moving notes in) takes the
  claim first and hands it over. Its `.notekpr-folder` is someone's
  file: only read without following links, only replaced by a rename.
- Running it by hand pops a window up: tests use `tests/e2e/desktop.py`
  (headless sway). The `auto-launch` crate writes `~/.config/autostart`
  whatever `XDG_CONFIG_HOME` says: give a test its own `HOME`.
