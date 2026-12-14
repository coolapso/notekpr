//! User-facing operations. Each one edits CRDT state locally (encrypting the
//! resulting update for sync) or calls the REST API for membership and keys.

mod files;
mod history;
mod host;
mod invitations;
mod note_sharing;
mod notes;
mod sharing;
mod transfer;
mod vaults;

pub use files::*;
pub use history::*;
pub use host::*;
pub use invitations::*;
pub use note_sharing::*;
pub use notes::*;
pub use sharing::*;
pub use transfer::*;
pub use vaults::*;

// What the topics above share: each starts with `use super::*`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use leptos::prelude::Update;
use leptos::prelude::*;
use notekpr_core::doc::{EntryKind, IndexDoc, NoteDoc, Picture, PictureSize};
use notekpr_core::engine::{self, ObjectMeta, PinStatus, VaultMeta, VaultReplica};
use notekpr_core::memberlog::{LogBody, LogEntry};
use notekpr_core::moving::{self, Unmovable, What};
use notekpr_core::protocol::*;
use notekpr_core::textdiff::Edit;
use notekpr_core::{attachments, markdown, order, paths};
use wasm_bindgen::JsCast;

use crate::editor::syntax::Target;
use crate::editor::{self, Host};
use crate::state::{self, Core, Route, error, info, local_update, navigate, step, success};
use crate::{api, ask, knowledge, render, util, zipfile};

fn now() -> i64 {
    util::now_ms()
}
