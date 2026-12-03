//! The notekpr CLI's library: profiles and local key storage, the
//! sync engine (REST catch-up + live WebSocket), the plaintext file mirror,
//! and the local agent gateway (HTTP). The `notekpr`
//! binary is a thin CLI over these modules; integration tests drive them
//! directly against an in-process server.

pub mod account;
pub mod api;
pub mod audit;
pub mod cli;
pub mod commands;
pub mod control;
pub mod folder_claim;
pub mod fsutil;
pub mod gateway;
pub mod hub;
pub mod invitations;
pub mod livesync;
pub mod manage;
pub mod mentions;
pub mod mirror;
pub mod note_shares;
pub mod ops;
pub mod prefs;
pub mod profile;
pub mod public;
pub mod recover;
pub mod secrets;
pub mod session;
pub mod setup;
pub mod store;
pub mod transfer;
pub mod ui;
pub mod vault;
