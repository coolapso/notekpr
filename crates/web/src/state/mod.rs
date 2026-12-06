//! Application state.
//!
//! [`Core`] holds everything non-reactive (keys, CRDT replicas, the socket).
//! [`Ui`] is a bundle of Leptos signals the views render from.
//!
//! **Who may take the state.** Only *edges* take it, with [`step`]: event
//! handlers, server messages, timers, each step of a background task between
//! two `await`s, and views reading what they show. Everything they call gets
//! it as a parameter (`c: &mut Core`), so it can't be taken a second time —
//! the compiler sees to that. An edge called while the state is taken is a
//! bug; the panic names both places. Browser events that may fire in the
//! middle of our own work (focus, blur, …) go through [`after_step`], which
//! runs them right after it instead.
//!
//! Work that can call back into the app synchronously — the editor, DOM
//! calls that fire events — happens at edges, outside [`step`].
//!
//! The rest is split by concern: `session` (sign-in, setup, devices),
//! `prefs`, `vaults`, `shares` (notes shared with us), `sync` (socket and
//! local edits), `presence` and `nav`; everything is re-exported here.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use leptos::prelude::Update;
use leptos::prelude::*;
use notekpr_core::crypto::Purpose;
use notekpr_core::doc::{EntryKind, NoteDoc, Picture};
use notekpr_core::engine::{self, ObjectMeta, Presence, VaultMeta, VaultReplica};
use notekpr_core::keys::{AccountPublic, AccountSecret, RecoveryKey};
use notekpr_core::protocol::*;
use notekpr_core::{paths, random_id};
use serde::{Deserialize, Serialize};

use crate::api;
use crate::editor::{Editor, RemoteCursor};
use crate::storage::{self, DeviceRecord, UiPrefs};
use crate::util::{self, now_ms};
use crate::width::NoteWidth;
use crate::ws::{ConnState, Socket};

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Loading,
    /// The desktop app, before a server was chosen ([`crate::desktop`]).
    Connect {
        error: Option<String>,
    },
    SignedOut {
        error: Option<String>,
    },
    Setup,
    ShowRecovery {
        key: String,
    },
    Enroll {
        pending: Option<(String, String)>,
        error: Option<String>,
    },
    /// The desktop app's initial setup for the open account, before its
    /// notes open (docs/desktop.md "Getting started"); `again` from
    /// Settings, where it asks everything again.
    DesktopSetup {
        again: bool,
    },
    Ready,
    Fatal(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Vault(String),
    Note(String, String),
    Trash(String),
    Settings(String),
    Device(Option<String>),
    /// A note shared with us individually (we are not a member of its vault).
    Shared(String, String),
    /// All quick notes (see `crate::quick`).
    Quick,
    /// A vault's drawings, as pictures (see `crate::drawings`).
    Drawings(String),
    /// A vault's notes and links as a graph.
    Graph(String),
}

impl Route {
    pub fn path(&self) -> String {
        match self {
            Route::Home => "/".into(),
            Route::Vault(v) => format!("/v/{v}"),
            Route::Note(v, n) => format!("/v/{v}/{n}"),
            Route::Trash(v) => format!("/v/{v}/trash"),
            Route::Settings(t) => format!("/settings/{t}"),
            Route::Device(Some(c)) => format!("/device?code={}", api::q(c)),
            Route::Device(None) => "/device".into(),
            Route::Shared(v, n) => format!("/s/{v}/{n}"),
            Route::Quick => "/quick".into(),
            Route::Drawings(v) => format!("/v/{v}/drawings"),
            Route::Graph(v) => format!("/v/{v}/graph"),
        }
    }

    pub fn parse(path: &str, search: &str) -> Route {
        let parts: Vec<&str> = path
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        match parts.as_slice() {
            ["v", v] => Route::Vault(v.to_string()),
            ["v", v, "trash"] => Route::Trash(v.to_string()),
            ["v", v, "graph"] => Route::Graph(v.to_string()),
            ["v", v, "drawings"] => Route::Drawings(v.to_string()),
            ["v", v, n] => Route::Note(v.to_string(), n.to_string()),
            ["s", v, n] => Route::Shared(v.to_string(), n.to_string()),
            ["quick"] => Route::Quick,
            ["settings"] => Route::Settings("account".into()),
            ["settings", t] => Route::Settings(t.to_string()),
            ["device"] => {
                let code = search
                    .trim_start_matches('?')
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("code="))
                    .map(|c| {
                        js_sys::decode_uri_component(c)
                            .ok()
                            .and_then(|s| s.as_string())
                            .unwrap_or_else(|| c.to_string())
                    });
                Route::Device(code)
            }
            _ => Route::Home,
        }
    }

    pub fn vault(&self) -> Option<&str> {
        match self {
            Route::Vault(v)
            | Route::Note(v, _)
            | Route::Trash(v)
            | Route::Graph(v)
            | Route::Drawings(v) => Some(v),
            _ => None,
        }
    }

    pub fn note(&self) -> Option<(&str, &str)> {
        match self {
            Route::Note(v, n) => Some((v, n)),
            _ => None,
        }
    }

    pub fn shared(&self) -> Option<(&str, &str)> {
        match self {
            Route::Shared(v, n) => Some((v, n)),
            _ => None,
        }
    }

    /// The note on screen, whether through its vault or shared individually.
    pub fn any_note(&self) -> Option<(&str, &str)> {
        self.note().or_else(|| self.shared())
    }
}

/// A note's or folder's icon, as shown: an emoji (or a few characters), or
/// a picture as a `data:` URL.
#[derive(Clone, Debug, PartialEq)]
pub enum EntryIcon {
    Text(String),
    Picture(String),
}

impl EntryIcon {
    pub fn of(e: &notekpr_core::doc::Entry) -> Option<Self> {
        Self::from_parts(e.icon.as_deref(), e.picture.as_ref())
    }

    /// The picture if there is one, else the icon.
    pub fn from_parts(icon: Option<&str>, picture: Option<&Picture>) -> Option<Self> {
        match (picture, icon) {
            (Some(p), _) => Some(EntryIcon::Picture(p.data_url())),
            (None, Some(i)) => Some(EntryIcon::Text(i.to_string())),
            (None, None) => None,
        }
    }
}

/// A note shared with us individually, for the views.
#[derive(Clone, Debug, PartialEq)]
pub struct SharedView {
    pub vault: String,
    pub note: String,
    pub title: String,
    pub icon: Option<EntryIcon>,
    pub role: Role,
    pub owner: String,
    pub added_at: i64,
    pub loaded: bool,
    pub error: Option<String>,
}

/// Bookkeeping for one note shared with us.
pub struct ShareState {
    pub info: SharedNote,
    pub title: String,
    /// Its icon or picture (from its metadata).
    pub icon: Option<EntryIcon>,
    /// Highest sequence number of this note we have seen (for resubscribing).
    pub seq: i64,
    /// Its content can be shown (restored from this browser's copy, or synced).
    pub loaded: bool,
    /// Caught up with the server this session.
    pub synced: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VaultView {
    pub id: String,
    pub name: String,
    /// The vault's icon (usually an emoji), if it has one.
    pub icon: Option<String>,
    /// Its picture as a `data:` URL, if it has a valid one.
    pub picture: Option<String>,
    pub role: Role,
    pub shared: bool,
    /// How many owners it has (as its membership log says; 1 until loaded).
    pub owners: usize,
    pub archived: bool,
    pub owner_id: String,
    pub loaded: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Live,
    Source,
    Reading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PresenceView {
    pub conn: u64,
    pub user_id: String,
    pub name: String,
    pub color: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Modal {
    QuickSwitch,
    /// The desktop app's accounts, and adding one.
    Accounts,
    Search(String),
    NewVault,
    Share(String),
    ShareNote(String, String),
    VaultSettings(String),
    History(String, String),
    ApproveDevice(DeviceInfo),
    Help,
    Rename {
        vault: String,
        id: String,
    },
    NewFolder {
        vault: String,
        parent: String,
    },
    Move {
        vault: String,
        id: String,
    },
    Import(String),
    /// Delete one's account, after saying what goes.
    DeleteAccount,
    /// Move a note, or a folder with everything in it, to another vault (a
    /// quick note to a vault).
    MoveToVault {
        vault: String,
        what: notekpr_core::moving::What,
    },
    /// Set the icon of a note or folder (`id` is `None` for a folder that
    /// only exists as the parent of others).
    EntryIcon {
        vault: String,
        id: Option<String>,
        path: String,
        folder: bool,
    },
}

#[derive(Clone, Copy)]
pub struct Ui {
    pub phase: RwSignal<Phase>,
    /// The desktop app's status (its Markdown folder), as it last said.
    pub desktop: RwSignal<crate::desktop::Status>,
    pub user: RwSignal<Option<UserInfo>>,
    pub server: RwSignal<Option<ServerInfo>>,
    pub vaults: RwSignal<Vec<VaultView>>,
    /// Notes shared with us individually.
    pub shared: RwSignal<Vec<SharedView>>,
    /// Bumped when who a note is shared with changes.
    pub shares_rev: RwSignal<u64>,
    pub route: RwSignal<Route>,
    pub tree_rev: RwSignal<u64>,
    pub content_rev: RwSignal<u64>,
    pub conn: RwSignal<ConnState>,
    /// Set while the server refuses changes (`Core::read_only`).
    pub read_only: RwSignal<Option<ReadOnly>>,
    /// Set while the server holds this person's changes back (`Core::held`).
    pub held: RwSignal<Option<Held>>,
    /// Vaults at their storage limit (`Core::full`).
    pub full: RwSignal<BTreeSet<String>>,
    /// Whether they are full because the server's storage is (every vault
    /// is then).
    pub server_full: RwSignal<bool>,
    /// The server needs a newer version of this page: nothing syncs until
    /// it is reloaded (`sync::outdated`).
    pub outdated: RwSignal<bool>,
    pub pending: RwSignal<usize>,
    pub presence: RwSignal<Vec<PresenceView>>,
    pub toasts: RwSignal<Vec<Toast>>,
    pub modal: RwSignal<Option<Modal>>,
    /// The question asked in the app's own dialog, over any modal
    /// (`crate::ask`).
    pub asking: RwSignal<Option<crate::ask::Question>>,
    pub pending_devices: RwSignal<Vec<DeviceInfo>>,
    /// Invitations to this person, and to the vaults they own (§5.6).
    pub invitations: RwSignal<InvitationsResponse>,
    pub sidebar: RwSignal<bool>,
    pub mode: RwSignal<ViewMode>,
    pub prefs_rev: RwSignal<u64>,
    /// Bumped when which notes are public changes (`state::public`).
    pub public_rev: RwSignal<u64>,
    pub ui_prefs: RwSignal<UiPrefs>,
    /// Side panel shown as an overlay on narrow screens (not persisted).
    pub panel_overlay: RwSignal<bool>,
    pub warning: RwSignal<Option<String>>,
    /// Bumped by a click outside any menu (or Escape): open menus close.
    pub close_menus: RwSignal<u64>,
    /// Bumped when comments changed (received, sent, stored).
    pub comments_rev: RwSignal<u64>,
    /// The comment button, composer or thread open on the note.
    pub comment_ui: RwSignal<CommentUi>,
    /// Bumped when our mentions (or which are read) may have changed.
    pub mentions_rev: RwSignal<u64>,
    /// A thread to open once its note is shown: (vault, note, thread).
    pub thread_to_open: RwSignal<Option<(String, String, String)>>,
    /// Bumped when the saved shapes may have changed (here or on
    /// another device: `crate::drawing::library`).
    pub library_rev: RwSignal<u64>,
}

thread_local! {
    static UI: Cell<Option<Ui>> = const { Cell::new(None) };
    static CORE: RefCell<Core> = RefCell::new(Core::default());
    /// Where the state was taken, while it is.
    static TAKEN: Cell<Option<&'static std::panic::Location<'static>>> = const { Cell::new(None) };
    /// Events that arrived while the state was taken: run right after.
    static LATER: RefCell<std::collections::VecDeque<Box<dyn FnOnce()>>> =
        RefCell::new(std::collections::VecDeque::new());
    static TOAST_ID: Cell<u64> = const { Cell::new(1) };
}

pub fn init_ui() -> Ui {
    let p = storage::ui_prefs();
    let mode = match p.editor_mode.as_str() {
        "source" => ViewMode::Source,
        "reading" => ViewMode::Reading,
        _ => ViewMode::Live,
    };
    let ui = Ui {
        phase: RwSignal::new(Phase::Loading),
        desktop: RwSignal::new(Default::default()),
        user: RwSignal::new(None),
        server: RwSignal::new(None),
        vaults: RwSignal::new(vec![]),
        shared: RwSignal::new(vec![]),
        shares_rev: RwSignal::new(0),
        route: RwSignal::new(current_route()),
        tree_rev: RwSignal::new(0),
        content_rev: RwSignal::new(0),
        conn: RwSignal::new(ConnState::Connecting),
        read_only: RwSignal::new(None),
        held: RwSignal::new(None),
        full: RwSignal::new(BTreeSet::new()),
        server_full: RwSignal::new(false),
        outdated: RwSignal::new(false),
        pending: RwSignal::new(0),
        presence: RwSignal::new(vec![]),
        toasts: RwSignal::new(vec![]),
        modal: RwSignal::new(None),
        asking: RwSignal::new(None),
        pending_devices: RwSignal::new(vec![]),
        invitations: RwSignal::new(InvitationsResponse::default()),
        sidebar: RwSignal::new(false),
        mode: RwSignal::new(mode),
        prefs_rev: RwSignal::new(0),
        public_rev: RwSignal::new(0),
        ui_prefs: RwSignal::new(p),
        panel_overlay: RwSignal::new(false),
        warning: RwSignal::new(None),
        close_menus: RwSignal::new(0),
        comments_rev: RwSignal::new(0),
        comment_ui: RwSignal::new(CommentUi::Closed),
        mentions_rev: RwSignal::new(0),
        thread_to_open: RwSignal::new(None),
        library_rev: RwSignal::new(0),
    };
    UI.with(|u| u.set(Some(ui)));
    ui
}

pub fn ui() -> Ui {
    UI.with(|u| u.get()).expect("UI initialised")
}

/// Take the app state for one step of work (edges only; see the module
/// docs). Taking it while it is taken is a bug: the panic says where both
/// happened.
#[track_caller]
pub fn step<R>(f: impl FnOnce(&mut Core) -> R) -> R {
    let here = std::panic::Location::caller();
    if let Some(at) = TAKEN.get() {
        panic!("the app state was taken at {here} while already taken at {at}");
    }
    TAKEN.set(Some(here));
    let r = CORE.with(|c| f(&mut c.borrow_mut()));
    TAKEN.set(None);
    run_later();
    r
}

/// Whether the state is taken (by the step running now).
pub fn busy() -> bool {
    TAKEN.get().is_some()
}

/// Run `f` now, or right after the step that is running: for browser
/// events that may fire in the middle of our own work (focus, blur, …), and
/// for edge work that code holding the state asks for (e.g. [`navigate`]
/// recording where we are).
pub fn after_step(f: impl FnOnce() + 'static) {
    if busy() {
        LATER.with(|l| l.borrow_mut().push_back(Box::new(f)));
    } else {
        f();
    }
}

fn run_later() {
    while let Some(f) = LATER.with(|l| l.borrow_mut().pop_front()) {
        f();
    }
}

/// What the desktop app says now ([`crate::desktop::watch`]): shown in its
/// settings; from the tray, "Settings" opens them; a notification of a
/// mention clicked opens its thread.
pub fn desktop_status(s: crate::desktop::Status) {
    let ui = ui();
    let before = ui.desktop.get_untracked();
    let asked = s.show_settings > before.show_settings;
    let opened = s
        .opened
        .clone()
        .filter(|o| before.opened.as_ref().is_none_or(|b| o.n > b.n));
    ui.desktop.set(s);
    if asked {
        match ui.phase.get_untracked() {
            Phase::Ready => navigate(Route::Settings("app".into())),
            // Stuck before the notes open: the app's accounts.
            Phase::Fatal(_) => ui.phase.set(Phase::Connect { error: None }),
            _ => {}
        }
    }
    if let Some(o) = opened
        && ui.phase.get_untracked() == Phase::Ready
    {
        mentions::open_mention(&o.vault, &o.note, &o.thread);
    }
}

pub fn current_route() -> Route {
    let loc = util::window().location();
    Route::parse(
        &loc.pathname().unwrap_or_default(),
        &loc.search().unwrap_or_default(),
    )
}

pub fn toast(kind: ToastKind, text: impl Into<String>) {
    let id = TOAST_ID.with(|t| {
        let v = t.get();
        t.set(v + 1);
        v
    });
    let ui = ui();
    ui.toasts.update(|t| {
        t.push(Toast {
            id,
            kind,
            text: text.into(),
        })
    });
    let ms = if kind == ToastKind::Error { 8000 } else { 4000 };
    util::set_timeout(ms, move || ui.toasts.update(|t| t.retain(|x| x.id != id)));
}

pub fn error(text: impl Into<String>) {
    toast(ToastKind::Error, text);
}

pub fn info(text: impl Into<String>) {
    toast(ToastKind::Info, text);
}

pub fn success(text: impl Into<String>) {
    toast(ToastKind::Success, text);
}

/// Encrypted, synced per-user data.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Prefs {
    #[serde(default)]
    pub favorites: Vec<(String, String)>,
    #[serde(default)]
    pub recent: Vec<(String, String)>,
    /// Trust-on-first-use pins: user id → account key fingerprint.
    #[serde(default)]
    pub pins: BTreeMap<String, String>,
    /// The default note width on all devices (`None`: each browser's own,
    /// `UiPrefs::note_width`).
    #[serde(default, deserialize_with = "crate::width::lenient")]
    pub note_width: Option<NoteWidth>,
    /// Notes given a width of their own, by id, the latest first.
    #[serde(default, deserialize_with = "crate::width::lenient_list")]
    pub note_widths: Vec<(String, NoteWidth)>,
    /// Which mentions of us were read (`mentions_seen`, `mentions_read`;
    /// the CLI marks them read too).
    #[serde(flatten)]
    pub mentions: notekpr_core::comments::MentionsRead,
    /// Shared vaults we alone own whose hint to add another owner we hid,
    /// knowing that nobody could take them over if we lost our account.
    #[serde(default)]
    pub owner_hints_hidden: Vec<String>,
    /// Pictures given to notes and folders lately, the latest first, by
    /// their ids (`Picture::id`): offered again while an entry has one
    /// ([`recent_pictures`]).
    #[serde(default)]
    pub recent_pictures: Vec<String>,
    /// The emojis picked as icons lately, the latest first.
    #[serde(default)]
    pub recent_icons: Vec<String>,
    /// Where each vault's membership log stood when last verified, by any
    /// of our apps: a new browser refuses a log that no longer contains it,
    /// or the vault shown without one.
    #[serde(default)]
    pub log_heads: notekpr_sync::members::LogHeads,
    /// For vaults whose notes are shared with us: who started the vault's
    /// membership log (its first entry's signer), as first shown. Keys of
    /// those notes are taken only from owners the server shows we can trace
    /// back to them (`memberlog::check_owner_proof`).
    #[serde(default)]
    pub share_roots: BTreeMap<String, String>,
    /// Public links (docs/protocol.md §5.7) this person turned off, or
    /// saw end: their apps never put up a copy under them again, whatever
    /// the server says. Never dropped by another copy (`keep_trust`).
    #[serde(default)]
    pub public_links_off: Vec<String>,
    /// People's post-quantum keys as first seen (#77, `notekpr_sync::pq`):
    /// user id → hash. Other keys later, or none, are refused. Never
    /// dropped or changed by another copy (`keep_trust`).
    #[serde(default)]
    pub pq_pins: BTreeMap<String, String>,
    /// One of the person's apps saw the server take post-quantum keys: one
    /// that stops is refused (`notekpr_sync::pq::server_takes_kem`). Never
    /// unset.
    #[serde(default)]
    pub kem_seen: bool,
    /// One of the person's apps saw the server take hybrid signatures
    /// (#79): one that stops is refused
    /// (`notekpr_sync::pq::server_takes_hybrid`). Never unset.
    #[serde(default)]
    pub hybrid_seen: bool,
    /// When one of them first saw it (ms; 0: not yet): only invitations and
    /// acceptances made before get their second half added
    /// (`invitations::add_pq_halves`). The earliest any copy says.
    #[serde(default)]
    pub hybrid_seen_at: i64,
    /// Goes up with every save. Inside the encryption, so the server can't
    /// change it: an older copy it hands out (e.g. one without a pin) is
    /// noticed and not used [W-M10].
    #[serde(default)]
    pub counter: u64,
}

pub struct PresenceEntry {
    pub vault: String,
    /// The note this was announced on (`None`: vault-wide).
    pub scope: Option<String>,
    pub user_id: String,
    pub presence: Presence,
    pub seen: i64,
}

/// Changes the server holds back (docs/protocol.md §9, "Limits per
/// person"): until when (ms), and whether because the account is suspended
/// (else the person's daily write allowance is used up).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    pub until: i64,
    pub suspended: bool,
}

#[derive(Default)]
pub struct Core {
    pub user_id: String,
    pub me: Option<MeResponse>,
    pub account: Option<AccountSecret>,
    pub device_id: Option<String>,
    pub vault_infos: BTreeMap<String, VaultInfo>,
    pub replicas: BTreeMap<String, VaultReplica>,
    pub vault_errors: BTreeMap<String, String>,
    /// Vaults whose content can be shown (restored from this browser's copy or synced).
    pub loaded: BTreeSet<String>,
    /// Vaults that finished their first catch-up this session.
    pub synced: BTreeSet<String>,
    pub cache: crate::cache::Tracker,
    pub socket: Option<Rc<Socket>>,
    pub conn_id: u64,
    /// The server refuses changes for now, as the socket last said
    /// (`ServerMessage::Mode`): edits stay queued until it accepts them.
    pub read_only: Option<ReadOnly>,
    /// The server holds this person's changes back for a while
    /// (`sync::set_held`): edits stay queued until then.
    pub held: Option<Held>,
    /// Subscriptions sent on this connection that haven't said `synced`
    /// (vault, and note for one shared on its own): sent again when the
    /// server refused one for now (`sync::retry_refused`).
    pub awaiting: BTreeSet<(String, Option<String>)>,
    /// A retry of refused subscriptions and pushes is due (one at a time).
    pub retrying: bool,
    /// Vaults at their storage limit, as the socket last said
    /// (`ServerMessage::VaultFull`, or a push refused with `vault_full`):
    /// their edits stay queued until they have room again.
    pub full: BTreeSet<String>,
    /// Upload bookkeeping per replica (`notekpr_sync::Outbox`).
    pub outboxes: BTreeMap<String, notekpr_sync::Outbox>,
    /// New notes' keys being registered, by (vault, note).
    pub registering: HashSet<(String, String)>,
    /// Verified membership logs, by vault (`state::members`).
    pub member_logs: BTreeMap<String, notekpr_sync::members::MemberLog>,
    /// Vaults whose log this app is starting or making require signed
    /// changes right now (`members::sign_vault`): one at a time, or both
    /// would append and the second be refused. A vault this app makes is in
    /// it from when it is added, so nothing else signs it from a later point.
    pub signing_logs: BTreeSet<String>,
    /// Vaults whose log this app last tried to write post-quantum keys
    /// into (#79): the log's head then, and when (`members::write_pq_keys`).
    pub pq_written: HashMap<String, (Vec<u8>, f64)>,
    /// Vault owners' account keys, checked against our pins this session.
    pub owner_keys: HashMap<String, notekpr_core::keys::AccountPublic>,
    pub prefs: Prefs,
    pub prefs_version: i64,
    pub editor: Option<(String, String, Rc<Editor>)>,
    pub presence: BTreeMap<u64, PresenceEntry>,
    pub attachment_urls: HashMap<String, String>,
    /// Attachments being loaded, and who else waits for each (its URL).
    pub attachment_loading: HashMap<String, Vec<futures::channel::oneshot::Sender<Option<String>>>>,
    pub dirty: BTreeSet<(String, String)>,
    pub last_touch: HashMap<(String, String), i64>,
    pub snapshotting: HashSet<(String, String)>,
    /// When we last stored a snapshot of a note (the server allows one per
    /// person and note every `SNAPSHOT_COOLDOWN_MS`).
    pub last_snapshot: HashMap<(String, String), i64>,
    pub users: HashMap<String, PublicUser>,
    /// Commenters' account keys beyond the membership logs (people a note
    /// is shared with see members' comments), checked against our pins.
    pub comment_keys: HashMap<String, notekpr_core::keys::AccountPublic>,
    /// The people who may be mentioned in a vault's comments (its members,
    /// as its log vouches for them), and when they were asked for.
    pub mention_people: HashMap<String, (i64, Vec<notekpr_core::comments::Person>)>,
    /// Mentions of us already announced (or there before a vault's first
    /// catch-up): comment ids.
    pub mentions_announced: HashSet<String>,
    /// Notes shared with us individually, by (vault, note). Their content
    /// lives in a members-less replica of the vault (`VaultReplica::member == false`).
    pub shares: BTreeMap<(String, String), ShareState>,
    /// Recipient replicas whose stored unsent changes were restored.
    pub shares_restored: BTreeSet<String>,
    /// Vaults / shared notes whose keys are being reloaded.
    pub reloading: HashSet<String>,
    /// Reloads asked for while one was running: run once more afterwards.
    pub reload_again: HashSet<String>,
    /// Vaults whose keys someone who left still knows are being renewed.
    pub renewing_keys: HashSet<String>,
    /// The shared note we last announced our presence on.
    pub presence_note: Option<(String, String)>,
    pub flush: util::Debounce,
    pub prefs_save: util::Debounce,
    pub presence_debounce: util::Debounce,
    pub content_debounce: util::Debounce,
    /// Index changes that arrived: what shows the tree and links is worked
    /// out again at most this often, not for each of an import's thousands.
    pub index_changes: util::Throttle,
    /// Per vault, [`Core::live_entries`] and the index revision they are of.
    live: RefCell<HashMap<String, (u64, Rc<Vec<notekpr_core::doc::Entry>>)>>,
    pub cursor: Option<(usize, usize)>,
    /// On the drawing open here: our pointer and what we selected, for the
    /// others drawing along.
    pub drawing_pointer: Option<engine::DrawingPointer>,
    pub drawing_selection: Vec<String>,
    /// When our pointer was last sent (ms), and whether a newer position
    /// waits to be.
    pub pointer_sent: i64,
    pub pointer_waiting: bool,
    /// When we last told the user that local storage is full.
    pub storage_warned_at: i64,
    /// Keys of a first-device setup whose upload failed, reused on retry.
    pub setup: Option<engine::AccountBootstrap>,
    /// Started from this browser's offline data; the normal checks run when
    /// the server is reachable again (`offline::finish_online`).
    pub offline_start: bool,
    /// Vaults' public notes (docs/protocol.md §5.7), as last listed.
    pub public: BTreeMap<String, Vec<notekpr_core::protocol::PublicLinkInfo>>,
    /// The keys of the public links this person made, by link id.
    pub public_keys: BTreeMap<String, notekpr_core::public::LinkKeys>,
    /// What each of those links' copy shows, as stored.
    pub public_known: BTreeMap<String, notekpr_core::public::PublicNote>,
    /// Their notes to check: (vault, note) → (when, first change waiting).
    pub public_due: BTreeMap<(String, String), (f64, f64)>,
    /// The check runs ([`public::changed`]).
    pub public_pump: bool,
}

impl Core {
    pub fn replica(&self, v: &str) -> Option<&VaultReplica> {
        self.replicas.get(v)
    }

    /// Number of documents with changes not yet confirmed by the server
    /// (queued, or held back as too large).
    pub fn pending_count(&self) -> usize {
        self.replicas
            .iter()
            .map(|(v, r)| {
                let held = self
                    .outboxes
                    .get(v)
                    .map(|o| o.held.as_slice())
                    .unwrap_or(&[]);
                r.pending
                    .iter()
                    .chain(held)
                    .map(|p| (v, &p.object_id))
                    .collect::<BTreeSet<_>>()
                    .len()
            })
            .sum()
    }
}

mod comments;
mod invitations;
mod members;
mod mentions;
mod nav;
mod offline;
pub(crate) mod pq;
mod prefs;
mod presence;
pub mod public;
mod session;
mod shares;
mod sync;
mod vaults;

pub use comments::*;
pub use invitations::*;
pub use members::{
    fresh_log, log_entry, log_entry_after, member_log, pin_member_key, reload_log, sign_made_vault,
    sign_vault, vouched, vouched_share, write_pq_keys_now,
};
pub use mentions::*;
pub use nav::*;
pub use offline::{
    disable as disable_offline, enable as enable_offline, enabled as offline_enabled,
    supported as offline_supported,
};
pub use prefs::*;
pub use presence::*;
pub use session::*;
pub use shares::*;
pub use sync::*;
pub use vaults::*;

// ------------------------------------------------------------------ queries

impl Core {
    pub fn note_title(&self, vault: &str, note: &str) -> Option<String> {
        self.replicas
            .get(vault)?
            .index
            .get(note)
            .map(|e| e.title().to_string())
    }

    /// An entry of a vault's file tree, also one in the trash; not one
    /// deleted for good (only the trash lists those, to undo it).
    pub fn entry(&self, vault: &str, id: &str) -> Option<notekpr_core::doc::Entry> {
        self.replicas
            .get(vault)?
            .index
            .get(id)
            .filter(|e| e.purged.is_none())
    }

    /// The person's quick notes: their vault of that kind (see
    /// `crate::quick`), once listed.
    pub fn quick_notes(&self) -> Option<String> {
        self.vault_infos
            .values()
            .find(|i| i.is_own_quick_notes(&self.user_id))
            .map(|i| i.id.clone())
    }

    pub fn is_quick_notes(&self, vault: &str) -> bool {
        self.vault_infos
            .get(vault)
            .is_some_and(|i| i.is_own_quick_notes(&self.user_id))
    }

    /// How many drawings `vault` may hold, as the vault list said.
    pub fn drawing_limit(&self, vault: &str) -> notekpr_core::protocol::Limit {
        self.vault_infos
            .get(vault)
            .map_or(notekpr_core::protocol::Limit::Unlimited, |i| {
                i.drawing_limit
            })
    }

    pub fn vault_name(&self, vault: &str) -> String {
        self.replicas
            .get(vault)
            .map(|r| r.meta.name.clone())
            .unwrap_or_default()
    }

    pub fn role(&self, vault: &str) -> Option<Role> {
        self.replicas.get(vault).map(|r| r.role.clone())
    }

    pub fn can_write(&self, vault: &str) -> bool {
        self.role(vault).is_some_and(|r| r.can_write())
    }

    pub fn is_owner(&self, vault: &str) -> bool {
        self.role(vault) == Some(Role::Owner)
    }

    /// How many owners the vault has, as its membership log says (1 without
    /// one).
    pub fn owner_count(&self, vault: &str) -> usize {
        self.member_logs
            .get(vault)
            .and_then(|l| l.state.as_ref())
            .map_or(1, |s| s.owners().count())
    }

    /// The vault's tasks (emptying the trash, the activity log): its owner
    /// and admins.
    pub fn can_administer(&self, vault: &str) -> bool {
        self.role(vault).is_some_and(|r| r.can_administer())
    }

    /// Whether the server is still sending what changed in the vault while
    /// this app didn't have it (its subscription hasn't said `synced`): a
    /// note may lack edits that are on their way, and so would a copy of it
    /// made now. Offline, it isn't: a copy has what is here.
    pub fn catching_up(&self, vault: &str) -> bool {
        self.awaiting.contains(&(vault.to_string(), None))
    }

    pub fn ensure_note_loaded(&mut self, vault: &str, note: &str) {
        if let Some(r) = self.replicas.get_mut(vault) {
            r.notes.entry(note.to_string()).or_insert_with(NoteDoc::new);
        }
    }

    /// The vault's entries that aren't trashed, each at the path it shows
    /// at. Worked out once per change of the index: the tree, links and
    /// the graph all ask for them on every change that arrives.
    pub fn live_entries(&self, vault: &str) -> Vec<notekpr_core::doc::Entry> {
        let Some(r) = self.replicas.get(vault) else {
            return vec![];
        };
        let rev = r.index.revision();
        if let Some((_, entries)) = self.live.borrow().get(vault).filter(|(at, _)| *at == rev) {
            return entries.as_ref().clone();
        }
        let entries: Rc<Vec<notekpr_core::doc::Entry>> = Rc::new(
            r.index
                .resolved_paths()
                .into_iter()
                .map(|(p, mut e)| {
                    e.path = p;
                    e
                })
                .collect(),
        );
        self.live
            .borrow_mut()
            .insert(vault.to_string(), (rev, entries.clone()));
        entries.as_ref().clone()
    }

    pub fn notes_of(&self, vault: &str) -> Vec<(String, String)> {
        self.live_entries(vault)
            .into_iter()
            .filter(|e| e.kind == EntryKind::Note)
            .map(|e| (e.id, e.path))
            .collect()
    }
}

pub fn new_id() -> String {
    random_id()
}

pub fn display_path(p: &str) -> String {
    paths::title(p).to_string()
}
