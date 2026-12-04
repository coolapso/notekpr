//! The client sync engine shared by the browser (wasm) client and the CLI.
//!
//! Both clients speak the same protocol; this crate holds the decisions they
//! must make the same way, so a fix lands once for both:
//!
//! * [`outbox`]: what to upload next — merging unsent updates per object,
//!   holding back what the server can't store, splitting into pushes — and
//!   what to do with acknowledgements and refusals.
//! * [`edits`]: turning local text changes into updates within the server's
//!   size limit.
//! * [`snapshot`]: when a snapshot may be stored.
//! * [`members`], [`pq`]: whom to trust — the membership log, people's
//!   post-quantum keys — and so whom keys are sealed to.
//! * [`recover_from_rollback`]: re-uploading after the server lost history.
//!
//! It is *sans-IO*: no sockets, timers, storage or async runtime. Clients feed
//! it what happened (a local edit, a server message, an HTTP answer) and do
//! what it returns. That keeps it the same on wasm and tokio (no `Send`
//! questions, no async traits) and lets one test suite cover the logic
//! without a network. Replica state itself (CRDT documents, keys, deferred
//! content, acknowledgements) stays in `notekpr_core::engine::VaultReplica`.

pub mod edits;
pub mod members;
pub mod outbox;
pub mod pq;
pub mod snapshot;

pub use outbox::{
    Held, HoldReason, Limits, NewKey, Outbox, Plan, Reaction, recover_from_rollback, stored_copies,
};
pub use snapshot::{Carrier, SnapshotAction, carrier_now, snapshot_action, snapshot_now};

#[cfg(test)]
mod tests;
