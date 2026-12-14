# crates/server: rules

Rules for changing the server (axum + SQLite). They come on top of the root
[AGENTS.md](../../AGENTS.md), whose hard rules hold here too; breaking one of
these is a bug, even if everything compiles and tests pass.

- sqlx 0.9 only accepts static SQL strings: no `format!` into queries — bind
  parameters, or write variants out literally.
- Authorization goes through `access.rs` (`member_role`, `object_access`, …);
  don't re-implement checks in handlers. SQL lives in `repo/` (the log's in
  `sync.rs`): handlers don't write queries.
- A write that depends on a role re-checks it inside its `BEGIN IMMEDIATE`
  transaction (`access::require_owner(&mut *tx, …)`), and membership, role
  and share changes run under `write_lock` in such a transaction — see the
  rule at the top of `access.rs`.
- Live events go through `hub.rs`'s `EventBus` only; publish log events after
  the commit, while still holding `write_lock` (its docs list what
  subscribers rely on).
- Only the server holding the database's writer lease writes (`writer.rs`):
  during an update the next version runs beside the old one on the same
  database. `state.write_lock.lock().await?` refuses on the other one;
  changing routes (and `GET`s that use something up: `CHANGING_GETS`) are
  held by `writer_guard` (`routes/mod.rs`), live connections by
  `ws::handler`; background work that writes runs while it holds
  `write_lock.work()`. Whatever live connections must hear about — the log,
  and access ending (sessions, membership, shares) — is written under the
  write lock. Something read once at start that another server can change is
  read again when taking over (`lib.rs`, `take_over`).
- While the server is read-only, every changing route is refused except
  those in `WRITABLE_WHEN_READ_ONLY` (`routes/mod.rs`): a new route is
  refused until added there, and only sign-in, revocation and administration
  belong there. Creating something a limit counts (accounts, vaults, agents)
  checks it inside the creating transaction (`instance.rs`).
- Only `routes/admin.rs` takes the `Admin` extractor (people with the admin
  role, or admin clients, which have no account) and checks a scope in each
  handler (`admin.require(AdminScope::…)`). Never accept it anywhere else:
  everything else takes a `Principal`, which keeps admin clients out of
  vaults.
