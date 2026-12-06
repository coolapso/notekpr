//! Live synchronisation over the WebSocket (`docs/protocol.md` §7).
//!
//! The loop subscribes to every open vault with `since = local seq`, applies
//! catch-up pages and live updates as they arrive (the server guarantees
//! per-vault order without gaps), reacts to vault and user events, and
//! reconnects with exponential backoff plus jitter — or, when the server
//! says it's restarting, about every second for a while. Local edits are uploaded
//! over REST by [`Hub::push`]; they come back over the socket like any other
//! update and are merged idempotently.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use futures::{SinkExt, StreamExt};
use notekpr_core::crypto::{self, CryptoError};
use notekpr_core::engine::EngineError;
use notekpr_core::keys;
use notekpr_core::protocol::*;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use crate::hub::Hub;
use crate::session::{SharedVault, random_duration};
use crate::ui;

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type Sink = futures::stream::SplitSink<Ws, Message>;

const PING_EVERY: Duration = Duration::from_secs(30);
const DEAD_AFTER: Duration = Duration::from_secs(95);
const SAVE_EVERY: Duration = Duration::from_secs(2);
const MAINTENANCE_EVERY: Duration = Duration::from_secs(60);

/// Why a connection ended.
enum Exit {
    Shutdown,
    Reconnect(String),
    /// The server is going away to be started again (an update).
    Restarting,
    /// The account is suspended: not back before it ends.
    Held(crate::api::Held),
}

/// How the server closed the connection.
fn closed(frame: Option<CloseFrame>) -> Exit {
    match frame {
        Some(f) if u16::from(f.code) == CLOSE_RESTARTING => Exit::Restarting,
        _ => Exit::Reconnect("connection closed by the server".into()),
    }
}

/// After the server said it's restarting, retry this often (spread out, so
/// not everyone comes back in the same instant) for up to `RESTART_WINDOW`,
/// instead of backing off.
const RESTART_RETRY: Duration = Duration::from_millis(250);
const RESTART_SPREAD: Duration = Duration::from_millis(1000);
const RESTART_WINDOW: Duration = Duration::from_secs(60);

/// An error that reconnecting cannot fix.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Fatal(pub String);

/// The server said it's restarting before the connection was ready.
#[derive(Debug, thiserror::Error)]
#[error("the server is restarting")]
struct Restarting;

/// The server refused the connection: the account is suspended for so long.
#[derive(Debug, thiserror::Error)]
#[error("the account is suspended")]
struct Suspended(crate::api::Held);

/// A suspension the server said of, with when it ends (`retry_after`).
fn suspension(retry_after: Option<u64>) -> crate::api::Held {
    crate::api::Held {
        wait: Duration::from_secs(retry_after.unwrap_or(60).max(1)),
        suspended: true,
    }
}

struct Backoff {
    attempt: u32,
    /// Retrying quickly until then: the server is restarting.
    quick_until: Option<Instant>,
}

impl Backoff {
    fn next(&mut self) -> Duration {
        if self.quick_until.is_some_and(|t| Instant::now() < t) {
            return RESTART_RETRY + random_duration(RESTART_SPREAD);
        }
        let base = Duration::from_secs(1u64 << self.attempt.min(6)).min(Duration::from_secs(60));
        self.attempt += 1;
        // ±25% jitter so many clients do not reconnect in lockstep after an outage.
        base * 3 / 4 + random_duration(base / 2)
    }

    fn reset(&mut self) {
        self.attempt = 0;
        self.quick_until = None;
    }

    /// The server is restarting: retry about every second for a while.
    fn restarting(&mut self) {
        self.attempt = 0;
        self.quick_until = Some(Instant::now() + RESTART_WINDOW);
    }
}

/// A connection that lasted this long was healthy: the next retry starts
/// with the shortest delay again.
const HEALTHY_AFTER: Duration = Duration::from_secs(30);

/// What to do after a connection ended.
#[derive(Debug)]
enum Next {
    Stop,
    Fail(anyhow::Error),
    Retry(String),
    /// The server is restarting: come back soon.
    RetrySoon,
    /// The account is suspended: come back when it ends.
    RetryAfter(crate::api::Held),
}

/// Only a [`Fatal`] error (session revoked or expired) ends live sync; any
/// other error — a socket write failing, a key fetch timing out — is
/// transient and means reconnecting (the server resends everything after
/// the local cursor), never leaving the daemon or gateway with stale data.
fn after_session(r: Result<Exit>) -> Next {
    match r {
        Ok(Exit::Shutdown) => Next::Stop,
        Ok(Exit::Reconnect(reason)) => Next::Retry(reason),
        Ok(Exit::Restarting) => Next::RetrySoon,
        Ok(Exit::Held(h)) => Next::RetryAfter(h),
        Err(e) if e.is::<Fatal>() => Next::Fail(e),
        Err(e) => Next::Retry(format!("{e:#}")),
    }
}

/// Run until `shutdown` becomes true or a fatal error (session revoked).
pub async fn run(hub: Arc<Hub>, mut shutdown: watch::Receiver<bool>) -> Result<()> {
    // Public copies are kept current here, as changes come.
    hub.set_live();
    let mut backoff = Backoff {
        attempt: 0,
        quick_until: None,
    };
    loop {
        if *shutdown.borrow() {
            return Ok(());
        }
        let next = match connect(&hub).await {
            Ok(ws) => {
                // Back: a restart is over.
                backoff.quick_until = None;
                // Invitations that came, or were accepted, meanwhile.
                let h = hub.clone();
                tokio::spawn(async move { crate::invitations::on_change(&h).await });
                let started = Instant::now();
                let r = session_loop(&hub, ws, &mut shutdown).await;
                // A connection that fails right away again and again keeps
                // backing off instead of hammering the server.
                if started.elapsed() >= HEALTHY_AFTER {
                    backoff.reset();
                }
                after_session(r)
            }
            Err(e) if e.is::<Fatal>() => Next::Fail(e),
            Err(e) if e.is::<Restarting>() => Next::RetrySoon,
            Err(e) => match e.downcast_ref::<Suspended>() {
                Some(Suspended(h)) => Next::RetryAfter(*h),
                None => Next::Retry(format!("{e:#}")),
            },
        };
        let reason = match next {
            Next::Stop => {
                hub.set_push_now(true);
                return Ok(());
            }
            Next::Fail(e) => {
                hub.set_online(false);
                hub.set_push_now(true);
                hub.save_all().await;
                return Err(e);
            }
            Next::Retry(reason) => reason,
            Next::RetrySoon => {
                backoff.restarting();
                "the server is restarting".to_string()
            }
            Next::RetryAfter(h) => {
                hub.set_online(false);
                hub.set_push_now(false);
                hub.hold(h);
                // Said here; the pushes after it end go on as usual.
                hub.take_held_news();
                hub.save_all().await;
                let pending: usize = {
                    let mut n = 0;
                    for v in hub.vaults() {
                        n += v.lock().await.replica.pending.len();
                    }
                    n
                };
                ui::status(&format!("offline: {}", h.explain(pending)));
                tokio::select! {
                    _ = tokio::time::sleep(h.retry_in() + Duration::from_secs(1)) => {}
                    _ = shutdown.changed() => {}
                }
                backoff.reset();
                continue;
            }
        };
        hub.set_online(false);
        hub.set_push_now(false);
        hub.save_all().await;
        let delay = backoff.next();
        ui::status(&format!(
            "offline ({reason}); retrying in {}s — local changes are kept",
            delay.as_secs().max(1)
        ));
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = shutdown.changed() => {}
        }
    }
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    if let Some(c) = CFG.get() {
        return Ok(c.clone());
    }
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(CFG.get_or_init(|| Arc::new(cfg)).clone())
}

async fn connect(hub: &Hub) -> Result<Ws> {
    let api = &hub.session.api;
    let url = api.ws_url();
    let token = match api.token().await {
        Ok(t) => t,
        Err(e) if e.is_offline() => return Err(anyhow!(e)),
        Err(e) if e.is_update_required() => return Err(Fatal(e.message()).into()),
        Err(e) => return Err(Fatal(format!("{e}")).into()),
    };
    let connector = if url.starts_with("wss://") {
        Some(Connector::Rustls(tls_config()?))
    } else {
        None
    };
    let cfg = WebSocketConfig::default()
        .max_message_size(Some(256 << 20))
        .max_frame_size(Some(64 << 20));
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async_tls_with_config(url.as_str(), Some(cfg), true, connector),
    )
    .await
    .map_err(|_| anyhow!("connection timed out"))?
    .map_err(|e| anyhow!("websocket connection failed: {e}"))?;
    let auth = serde_json::to_string(&ClientMessage::Auth {
        token,
        app: Some(crate::api::app()),
    })?;
    ws.send(Message::Text(auth.into())).await?;
    let first = tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .map_err(|_| anyhow!("no answer to authentication"))?
        .ok_or_else(|| anyhow!("connection closed during authentication"))??;
    let msg: ServerMessage = match first {
        Message::Text(t) => serde_json::from_str(t.as_str())?,
        // A server waiting to take over from the one it replaces, or
        // handing over: back in a moment.
        Message::Close(frame) if matches!(closed(frame.clone()), Exit::Restarting) => {
            return Err(Restarting.into());
        }
        other => return Err(anyhow!("unexpected first frame: {other:?}")),
    };
    match msg {
        ServerMessage::Ready { .. } => Ok(ws),
        // Retrying can't help: live sync stops and says so.
        ServerMessage::Error { code, message, .. } if code == ERROR_UPDATE_REQUIRED => {
            Err(Fatal(crate::api::update_required_message(&message)).into())
        }
        ServerMessage::Error {
            code, retry_after, ..
        } if code == ERROR_SUSPENDED => Err(Suspended(suspension(retry_after)).into()),
        ServerMessage::Error { code, .. } if code == "unauthorized" => {
            if hub.session.kind == PrincipalKind::Agent {
                api.invalidate_token().await;
                Err(anyhow!("agent token rejected; requesting a new one"))
            } else {
                Err(Fatal(
                    "the session expired or was revoked; run `notekpr login` again (local data is kept)".into(),
                )
                .into())
            }
        }
        other => Err(anyhow!("unexpected answer to authentication: {other:?}")),
    }
}

async fn send(sink: &mut Sink, m: &ClientMessage) -> Result<()> {
    sink.send(Message::Text(serde_json::to_string(m)?.into()))
        .await?;
    Ok(())
}

/// Subscribe to a vault. Returns false (and sends nothing) for a vault that
/// is not open or read-only here: such a vault never reports `Synced`, so it
/// must not be waited for.
async fn subscribe(hub: &Hub, sink: &mut Sink, vault_id: &str) -> Result<bool> {
    let Some(v) = hub.get(vault_id) else {
        return Ok(false);
    };
    let since = {
        let mut g = v.lock().await;
        if g.read_only.is_some() {
            return Ok(false);
        }
        // The server says so first thing if it's full.
        g.full = false;
        g.replica.seq
    };
    send(
        sink,
        &ClientMessage::Subscribe {
            vault_id: vault_id.to_string(),
            since: Some(since),
            object_id: None,
        },
    )
    .await?;
    Ok(true)
}

struct Conn {
    /// Vaults whose initial catch-up finished on this connection.
    synced: BTreeSet<String>,
    subscribed: BTreeSet<String>,
    /// Subscriptions the server refused for now (`rate_limited`): sent
    /// again then.
    resubscribe: Vec<(String, Instant)>,
    announced: bool,
    nonce: u64,
}

/// [`Hub::upgrade_pq`] beside the live connection.
fn spawn_upgrade(hub: &Arc<Hub>) {
    let h = hub.clone();
    tokio::spawn(async move { h.upgrade_pq().await });
}

async fn session_loop(
    hub: &Arc<Hub>,
    ws: Ws,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<Exit> {
    let (mut sink, mut stream) = ws.split();
    let mut conn = Conn {
        synced: BTreeSet::new(),
        subscribed: BTreeSet::new(),
        resubscribe: Vec::new(),
        announced: false,
        nonce: 0,
    };
    hub.set_online(true);
    // The server may have been updated meanwhile: what it takes, again,
    // and post-quantum keys if they're due (it may take them now).
    hub.session.forget_server_info();
    spawn_upgrade(hub);
    // Pick up vaults shared while we were away before subscribing.
    if let Ok(list) = hub.session.api.vaults().await
        && let Err(e) = hub.open_listed(&list).await
    {
        tracing::warn!("refreshing the vault list: {e:#}");
    }
    // Quick notes deleted while offline go for good now.
    if let Err(e) = crate::ops::purge_deleted_quick_notes(hub).await {
        tracing::warn!("deleting quick notes: {e:#}");
    }
    for id in hub.vault_ids() {
        // Only vaults actually subscribed are waited for: a read-only one
        // would otherwise keep live uploads off after every reconnect.
        if subscribe(hub, &mut sink, &id).await? {
            conn.subscribed.insert(id);
        }
    }
    if conn.subscribed.is_empty() {
        announce(hub, &mut conn).await;
    }
    let mut last_rx = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut save = tokio::time::interval(SAVE_EVERY);
    let mut maintenance = tokio::time::interval(MAINTENANCE_EVERY);
    let mut each_second = tokio::time::interval(Duration::from_secs(1));
    ping.tick().await;
    save.tick().await;
    maintenance.tick().await;
    loop {
        tokio::select! {
            msg = stream.next() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => return Ok(Exit::Reconnect(format!("connection error: {e}"))),
                    None => return Ok(Exit::Reconnect("connection closed by the server".into())),
                };
                last_rx = Instant::now();
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(frame) => return Ok(closed(frame)),
                    _ => continue,
                };
                let parsed: ServerMessage = match serde_json::from_str(text.as_str()) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::warn!("ignoring an unrecognised server message: {e}");
                        continue;
                    }
                };
                if let Some(exit) = handle(hub, parsed, &mut sink, &mut conn).await? {
                    return Ok(exit);
                }
            }
            _ = ping.tick() => {
                if last_rx.elapsed() > DEAD_AFTER {
                    return Ok(Exit::Reconnect("no traffic from the server".into()));
                }
                conn.nonce += 1;
                send(&mut sink, &ClientMessage::Ping { nonce: conn.nonce }).await?;
            }
            _ = save.tick() => hub.save_all().await,
            _ = maintenance.tick() => spawn_maintenance(hub.clone()),
            _ = each_second.tick() => {
                // Refused subscriptions, once the server said.
                let now = Instant::now();
                let due: Vec<String> = conn
                    .resubscribe
                    .iter()
                    .filter(|(_, at)| *at <= now)
                    .map(|(v, _)| v.clone())
                    .collect();
                conn.resubscribe.retain(|(_, at)| *at > now);
                for v in due {
                    if !subscribe(hub, &mut sink, &v).await? {
                        close(hub, &mut conn, &v, "the vault is no longer open").await;
                    }
                }
                // Changes the server holds back (from any push: the
                // Markdown folder, the gateway, a command): said once, and
                // pushed again when it says.
                if let Some(h) = hub.take_held_news() {
                    after_hold(hub, h).await;
                }
                // Public notes' copies that are due.
                let h = hub.clone();
                tokio::spawn(async move { h.public.put_up_due(&h).await });
            }
            _ = shutdown.changed() => {
                let _ = sink.send(Message::Close(None)).await;
                hub.save_all().await;
                return Ok(Exit::Shutdown);
            }
        }
    }
}

/// A vault became read-only (deleted, access revoked): stop waiting for it.
async fn close(hub: &Hub, conn: &mut Conn, vault_id: &str, reason: &str) {
    hub.close_vault(vault_id, reason).await;
    conn.subscribed.remove(vault_id);
    if conn.subscribed.iter().all(|id| conn.synced.contains(id)) {
        announce(hub, conn).await;
    }
}

async fn announce(hub: &Hub, conn: &mut Conn) {
    if conn.announced {
        return;
    }
    conn.announced = true;
    hub.set_push_now(true);
    let n = hub.vault_ids().len();
    ui::status(&format!("connected: {n} vault(s) live"));
}

/// Revision after an editing session: a note idle this long with at least
/// this many updates since its last snapshot gets one.
pub const SESSION_IDLE: Duration = Duration::from_secs(120);
pub const SESSION_MIN_UPDATES: u32 = 5;

pub fn read_only_reason(why: ReadOnly) -> &'static str {
    match why {
        ReadOnly::Manual | ReadOnly::Other => "the server is read-only for now",
        ReadOnly::StorageFull => "the server's storage is full",
    }
}

fn spawn_maintenance(hub: Arc<Hub>) {
    if hub.server_read_only().is_some() || hub.held().is_some() {
        return;
    }
    tokio::spawn(async move {
        hub.snapshot_idle(SESSION_IDLE, SESSION_MIN_UPDATES).await;
        for v in hub.vaults() {
            if let Err(e) = hub.session.compact(&v, Some(Duration::from_secs(10))).await {
                tracing::warn!("compaction failed: {e:#}");
            }
        }
    });
}

/// The server holds changes back: say so, and push every vault again once
/// it may be over ([`crate::api::Held::retry_in`]).
async fn after_hold(hub: &Arc<Hub>, h: crate::api::Held) {
    let mut pending = 0;
    for v in hub.vaults() {
        pending += v.lock().await.replica.pending.len();
    }
    ui::status(&h.explain(pending));
    let hub = hub.clone();
    tokio::spawn(async move {
        tokio::time::sleep(h.retry_in() + Duration::from_secs(1)).await;
        for id in hub.vault_ids() {
            spawn_push(&hub, &id);
        }
    });
}

/// Notes kept from unsent edits of notes deleted elsewhere (the vault's
/// rescue): shown (the mirror writes them) and uploaded like any local change.
async fn upload_rescued(hub: &Arc<Hub>, vault_id: &str, rescued: Vec<String>) {
    if !rescued.is_empty() {
        hub.local_changed(vault_id, rescued, true).await;
    }
}

fn spawn_push(hub: &Arc<Hub>, vault_id: &str) {
    let hub = hub.clone();
    let id = vault_id.to_string();
    tokio::spawn(async move {
        match hub.push(&id).await {
            // Held back by the server: the live loop says so, and pushes
            // again when it ends (`after_hold`).
            Ok(o) if o.held.is_some() => {}
            Ok(o) if o.pushed > 0 || o.blobs > 0 => {
                tracing::debug!(vault = %id, pushed = o.pushed, blobs = o.blobs, "uploaded local changes")
            }
            Ok(_) => {}
            Err(e) => ui::warn(&format!("upload failed (will retry): {e:#}")),
        }
    });
}

/// Whether a ciphertext uses a key we do not hold yet: a newer vault-key
/// epoch (rotated), or a document-key epoch (top bit set, an individually
/// shared note) missing from that note's keyring. Document epochs are always
/// "greater" than vault epochs, so comparing them with the vault's current
/// epoch made every page with a shared note refetch all keys.
/// Content by someone our copy of the membership log doesn't know waits for
/// a fresh copy: reload it in the background and check that content again.
fn reload_log_if_needed(hub: &Arc<Hub>, v: &SharedVault) {
    let (h, v) = (hub.clone(), v.clone());
    tokio::spawn(async move {
        if v.lock().await.replica.needs_log() {
            match h.session.reload_member_log(&v).await {
                Ok(a) => {
                    let id = v.lock().await.id().to_string();
                    h.emit_applied(&id, &a, false);
                }
                Err(e) => tracing::warn!("reloading the membership log: {e:#}"),
            }
            // What passed may still need a key we don't have yet.
            if v.lock().await.replica.needs_keys()
                && let Err(e) = h.session.refresh_keys(&v).await
            {
                tracing::warn!("refreshing vault keys: {e:#}");
            }
        }
    });
}

pub(crate) fn missing_epoch<'a>(
    v: &crate::vault::Vault,
    mut items: impl Iterator<Item = (&'a str, &'a [u8])>,
) -> bool {
    let current = v.replica.keyring.current_epoch().unwrap_or(0);
    items.any(|(object_id, payload)| match crypto::sym_epoch(payload) {
        Ok(e) if keys::is_doc_epoch(e) => v
            .replica
            .doc_keys
            .get(object_id)
            .is_none_or(|ring| ring.get(e).is_none()),
        Ok(e) => e > current,
        Err(_) => false,
    })
}

fn is_missing_epoch(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<EngineError>(),
        Some(EngineError::Crypto(CryptoError::MissingEpoch(_)))
    )
}

/// Fetch the notes whose deletion for good was undone (in the background:
/// the cursor waits for them, so a failure is retried with the next
/// catch-up).
/// Owner: renew keys someone who no longer has access still knows.
async fn renew_pending_keys(hub: &Hub, v: &SharedVault) {
    if let Err(e) = hub.session.renew_pending_keys(v).await {
        ui::warn(&format!(
            "could not renew a key someone who left still knows: {e:#}"
        ));
    }
}

fn spawn_fetch_restored(hub: &Arc<Hub>, vault_id: &str, a: &notekpr_core::engine::Applied) {
    if a.restored.is_empty() {
        return;
    }
    let (h, vault_id, ids) = (hub.clone(), vault_id.to_string(), a.restored.clone());
    tokio::spawn(async move {
        let Some(v) = h.get(&vault_id) else {
            return;
        };
        for o in ids {
            match h.session.fetch_restored(&v, &o).await {
                Ok(a) => h.emit_applied(&vault_id, &a, false),
                Err(e) => tracing::warn!("fetching a restored note: {e:#}"),
            }
        }
    });
}

async fn handle(
    hub: &Arc<Hub>,
    msg: ServerMessage,
    sink: &mut Sink,
    conn: &mut Conn,
) -> Result<Option<Exit>> {
    let session = &hub.session;
    match msg {
        ServerMessage::Changes { vault_id, changes } => {
            let Some(v) = hub.get(&vault_id) else {
                return Ok(None);
            };
            let needs_keys = {
                let g = v.lock().await;
                let it = changes
                    .updates
                    .iter()
                    .map(|u| (u.object_id.as_str(), u.payload.as_slice()))
                    .chain(
                        changes
                            .snapshots
                            .iter()
                            .map(|s| (s.object_id.as_str(), s.payload.as_slice())),
                    );
                missing_epoch(&g, it)
            };
            if needs_keys && let Err(e) = session.refresh_keys(&v).await {
                tracing::warn!("refreshing vault keys: {e:#}");
            }
            let mut g = v.lock().await;
            g.check_rollback(changes.head_seq);
            let a = g.apply_changes(&changes);
            let rescued = g.take_rescued();
            drop(g);
            hub.emit_applied(&vault_id, &a, false);
            upload_rescued(hub, &vault_id, rescued).await;
            reload_log_if_needed(hub, &v);
            spawn_fetch_restored(hub, &vault_id, &a);
        }
        ServerMessage::Restored {
            vault_id,
            object_id,
            seq,
        } => {
            if let Some(v) = hub.get(&vault_id) {
                let a = v.lock().await.apply_restore(&object_id, seq);
                hub.emit_applied(&vault_id, &a, false);
                spawn_fetch_restored(hub, &vault_id, &a);
            }
        }
        ServerMessage::Synced {
            vault_id, head_seq, ..
        } => {
            let Some(v) = hub.get(&vault_id) else {
                return Ok(None);
            };
            let needs_keys = {
                let mut g = v.lock().await;
                g.check_rollback(head_seq);
                g.synced(head_seq);
                g.last_sync = Some(notekpr_core::now_ms());
                if let Err(e) = g.save() {
                    ui::warn(&format!("saving the local copy: {e:#}"));
                }
                g.replica.needs_keys()
            };
            conn.synced.insert(vault_id.clone());
            spawn_push(hub, &vault_id);
            let h = hub.clone();
            let public_of = vault_id.clone();
            tokio::spawn(async move {
                // The public notes this person made: checked now.
                if let Err(e) = h.public.refresh(&h.session, &public_of).await {
                    tracing::warn!("loading public notes: {e:#}");
                }
                // Content kept for a key that could not be fetched before.
                if needs_keys && let Err(e) = h.session.refresh_keys(&v).await {
                    tracing::warn!("refreshing keys: {e:#}");
                }
                if let Err(e) = h.session.grant_missing_keys(&v).await {
                    tracing::warn!("granting keys: {e:#}");
                }
                renew_pending_keys(&h, &v).await;
                // Entries deleted for good that the server no longer keeps.
                if let Ok(days) = h.session.server_info().await.map(|i| i.purge_undo_days) {
                    let id = v.lock().await.id().to_string();
                    if let Err(e) = crate::ops::forget_erased(&h, &id, days).await {
                        tracing::warn!("tidying what was deleted for good: {e:#}");
                    }
                }
                // Caught up: files of the quick notes no note links to go.
                if v.lock().await.is_quick_notes()
                    && let Err(e) =
                        crate::ops::drop_unlinked_quick_files(&h, notekpr_core::now_ms()).await
                {
                    tracing::warn!("tidying the quick notes: {e:#}");
                }
            });
            if conn.subscribed.iter().all(|id| conn.synced.contains(id)) {
                announce(hub, conn).await;
            }
        }
        ServerMessage::Update { vault_id, update } => {
            let Some(v) = hub.get(&vault_id) else {
                return Ok(None);
            };
            let mut res = v.lock().await.apply_update(&update);
            if let Err(e) = &res
                && is_missing_epoch(e)
            {
                // The update is kept (deferred) and replayed once the keys
                // could be fetched; a failed fetch does not end live sync.
                match session.refresh_keys(&v).await {
                    Ok(()) => res = v.lock().await.apply_update(&update),
                    Err(e) => ui::warn(&format!(
                        "could not fetch keys (will retry; content is kept): {e:#}"
                    )),
                }
            }
            match res {
                Ok(a) => hub.emit_applied(&vault_id, &a, false),
                Err(e) => {
                    tracing::warn!(vault = %vault_id, "skipped an update that could not be applied: {e:#}")
                }
            }
            reload_log_if_needed(hub, &v);
        }
        ServerMessage::Snapshot { vault_id, snapshot } => {
            let Some(v) = hub.get(&vault_id) else {
                return Ok(None);
            };
            let mut res = v.lock().await.apply_snapshot(&snapshot);
            if let Err(e) = &res
                && is_missing_epoch(e)
            {
                match session.refresh_keys(&v).await {
                    Ok(()) => res = v.lock().await.apply_snapshot(&snapshot),
                    Err(e) => ui::warn(&format!(
                        "could not fetch keys (will retry; content is kept): {e:#}"
                    )),
                }
            }
            match res {
                Ok(a) => hub.emit_applied(&vault_id, &a, false),
                Err(e) => {
                    tracing::warn!(vault = %vault_id, "skipped a snapshot that could not be applied: {e:#}")
                }
            }
        }
        ServerMessage::SnapshotCreated {
            vault_id,
            object_id,
            ..
        } => {
            if let Some(v) = hub.get(&vault_id) {
                let mut g = v.lock().await;
                g.replica.snapshot_created(&object_id);
                g.mark_state_dirty();
            }
        }
        ServerMessage::Purged {
            vault_id,
            object_id,
            seq,
        } => {
            if let Some(v) = hub.get(&vault_id) {
                let (a, rescued) = {
                    let mut g = v.lock().await;
                    (g.apply_purge(&object_id, seq), g.take_rescued())
                };
                hub.emit_applied(&vault_id, &a, false);
                upload_rescued(hub, &vault_id, rescued).await;
            }
        }
        ServerMessage::Ack {
            vault_id,
            results,
            rejected,
        } => {
            if let Some(v) = hub.get(&vault_id) {
                let (reaction, rescued) = {
                    let mut g = v.lock().await;
                    (g.ack(&results, &rejected, true), g.take_rescued())
                };
                upload_rescued(hub, &vault_id, rescued).await;
                if reaction.reload_keys
                    && let Err(e) = session.refresh_keys(&v).await
                {
                    tracing::warn!("refreshing vault keys: {e:#}");
                }
                if reaction.resend || reaction.reload_keys {
                    spawn_push(hub, &vault_id);
                }
            }
        }
        ServerMessage::VaultEvent { vault_id, event } => {
            let Some(v) = hub.get(&vault_id) else {
                return Ok(None);
            };
            match event {
                VaultEventKind::KeyRotated => {
                    if let Err(e) = session.refresh_keys(&v).await {
                        ui::warn(&format!("could not fetch the rotated vault key: {e:#}"));
                    }
                }
                // An event from a newer release: reload the vault.
                VaultEventKind::MetaChanged
                | VaultEventKind::RoleChanged
                | VaultEventKind::Other => {
                    let h = hub.clone();
                    tokio::spawn(async move {
                        if let Err(e) = h.session.refresh_vault(&v).await {
                            tracing::warn!("refreshing vault: {e:#}");
                        }
                    });
                }
                VaultEventKind::MembersChanged => {
                    let h = hub.clone();
                    let public_of = vault_id.clone();
                    tokio::spawn(async move {
                        // A link ends when its maker stops being an owner.
                        if let Err(e) = h.public.refresh(&h.session, &public_of).await {
                            tracing::warn!("loading public notes: {e:#}");
                        }
                        match h.session.grant_missing_keys(&v).await {
                            Ok(names) if !names.is_empty() => ui::status(&format!(
                                "shared the vault key with {}",
                                names.join(", ")
                            )),
                            Ok(_) => {}
                            Err(e) => tracing::warn!("granting keys: {e:#}"),
                        }
                        renew_pending_keys(&h, &v).await;
                    });
                }
                VaultEventKind::Deleted => {
                    close(hub, conn, &vault_id, "the vault was deleted by its owner").await
                }
                VaultEventKind::AccessRevoked => {
                    close(
                        hub,
                        conn,
                        &vault_id,
                        "your access to this vault was revoked",
                    )
                    .await
                }
            }
        }
        ServerMessage::ObjectEvent {
            vault_id,
            object_id,
            event,
        } => {
            // A note of a vault we sync got (or rotated) its own key: reload
            // that note's keys only (also for an event from a newer release).
            if matches!(
                event,
                ObjectEventKind::Shared | ObjectEventKind::KeyRotated | ObjectEventKind::Other
            ) && let Some(v) = hub.get(&vault_id)
                && let Err(e) = session.refresh_note_keys(&v, &object_id).await
            {
                ui::warn(&format!("could not fetch the note's key: {e:#}"));
            }
            // Its public link was made, ended or given a new copy.
            if event == ObjectEventKind::PublicChanged {
                let h = hub.clone();
                tokio::spawn(async move {
                    if let Err(e) = h.public.refresh(&h.session, &vault_id).await {
                        tracing::warn!("loading public notes: {e:#}");
                    }
                });
                return Ok(None);
            }
            // Someone it was shared with may have gone: the owner renews its key.
            if event == ObjectEventKind::SharesChanged
                && let Some(v) = hub.get(&vault_id)
            {
                let h = hub.clone();
                tokio::spawn(async move { renew_pending_keys(&h, &v).await });
            }
        }
        ServerMessage::UserEvent { event } => match event {
            // (An event from a newer release: the vault list is what we keep.)
            UserEventKind::VaultsChanged | UserEventKind::Other => {
                let opened = match session.api.vaults().await {
                    Ok(list) => hub.open_listed(&list).await,
                    Err(e) => Err(anyhow!(e)),
                };
                match opened {
                    Ok(ids) => {
                        for id in ids {
                            let name = match hub.get(&id) {
                                Some(v) => v.lock().await.name().to_string(),
                                None => id.clone(),
                            };
                            ui::status(&format!("vault '{name}' is now available"));
                            if subscribe(hub, sink, &id).await? {
                                conn.subscribed.insert(id);
                            }
                        }
                    }
                    Err(e) => tracing::warn!("refreshing the vault list: {e:#}"),
                }
            }
            UserEventKind::SessionRevoked => {
                if session.kind == PrincipalKind::Agent {
                    session.api.invalidate_token().await;
                    return Ok(Some(Exit::Reconnect("agent token expired".into())));
                }
                return Err(Fatal(
                    "this session was revoked or expired; run `notekpr login` again (local data is kept)".into(),
                )
                .into());
            }
            UserEventKind::DevicePending => {
                ui::status("a new device is waiting for approval: run `notekpr devices list`")
            }
            UserEventKind::DevicesChanged => {}
            UserEventKind::SharesChanged => {
                ui::status("a note was shared with you (or unshared): `notekpr shared list`")
            }
            UserEventKind::InvitationsChanged => {
                let h = hub.clone();
                tokio::spawn(async move { crate::invitations::on_change(&h).await });
            }
        },
        ServerMessage::Error {
            code,
            message,
            vault_id,
            retry_after,
        } => {
            if code == ERROR_SUSPENDED {
                return Ok(Some(Exit::Held(suspension(retry_after))));
            }
            if code == "unauthorized" {
                if session.kind == PrincipalKind::Agent {
                    session.api.invalidate_token().await;
                    return Ok(Some(Exit::Reconnect("agent token expired".into())));
                }
                return Err(Fatal(format!("{message}; run `notekpr login` again")).into());
            }
            match vault_id {
                Some(v) if code == "stale_key" => {
                    if let Some(sv) = hub.get(&v) {
                        let _ = session.refresh_keys(&sv).await;
                    }
                }
                Some(v) if code == "not_found" => {
                    close(hub, conn, &v, "the vault is no longer accessible").await
                }
                Some(v) if code == ERROR_VAULT_FULL => {
                    if let Some(sv) = hub.get(&v) {
                        sv.lock().await.full = true;
                    }
                }
                // A subscription refused for now (too many at once): again
                // when the server says.
                Some(v)
                    if code == ERROR_RATE_LIMITED
                        && conn.subscribed.contains(&v)
                        && !conn.synced.contains(&v) =>
                {
                    let wait = Duration::from_secs(retry_after.unwrap_or(1).clamp(1, 60));
                    conn.resubscribe.push((v, Instant::now() + wait));
                }
                Some(v) => tracing::warn!(vault = %v, code, "server error: {message}"),
                None => tracing::warn!(code, "server error: {message}"),
            }
        }
        ServerMessage::Mode { read_only } => {
            let was = hub.server_read_only();
            if hub.set_server_read_only(read_only) {
                match read_only {
                    Some(why) => ui::status(&format!(
                        "{}: local changes are kept and uploaded when it accepts changes again",
                        read_only_reason(why)
                    )),
                    None if was.is_some() => {
                        ui::status("the server accepts changes again: uploading local changes");
                        spawn_upgrade(hub);
                        // Vaults still catching up push when they're synced.
                        for id in &conn.synced {
                            spawn_push(hub, id);
                        }
                    }
                    None => {}
                }
            }
        }
        ServerMessage::VaultFull {
            vault_id,
            full,
            server,
        } => {
            let Some(v) = hub.get(&vault_id) else {
                return Ok(None);
            };
            let (was, by_server, name, quick_notes) = {
                let mut g = v.lock().await;
                let was = std::mem::replace(&mut g.full, full);
                let by_server = std::mem::replace(&mut g.full_by_server, full && server);
                (was, by_server, g.name().to_string(), g.is_quick_notes())
            };
            // The server's storage: said once for all its vaults.
            if full && server {
                if !was && !hub.server_full.swap(true, Ordering::Relaxed) {
                    ui::status(
                        "the server's storage is full: local changes are kept and uploaded once there's room (delete something for good, or ask your administrator for more room)",
                    );
                }
            } else if by_server {
                // The server has room again (this vault may be at its own
                // limit still).
                if hub.server_full.swap(false, Ordering::Relaxed) {
                    ui::status("the server has room again: uploading local changes");
                }
                if !full && conn.synced.contains(&vault_id) {
                    spawn_push(hub, &vault_id);
                }
            } else if full && !was {
                ui::status(&if quick_notes {
                    "your quick notes are full: local changes are kept and uploaded once they have room (delete a quick note, or ask your administrator for more room)".to_string()
                } else {
                    format!(
                        "vault '{name}' is full: local changes are kept and uploaded once it has room (delete something in it for good, or ask your administrator to raise its limit: its id is {vault_id})"
                    )
                });
            } else if was && !full {
                ui::status(&if quick_notes {
                    "your quick notes have room again: uploading local changes".to_string()
                } else {
                    format!("vault '{name}' has room again: uploading local changes")
                });
                if conn.synced.contains(&vault_id) {
                    spawn_push(hub, &vault_id);
                }
            }
        }
        ServerMessage::Ready { .. }
        | ServerMessage::Pong { .. }
        | ServerMessage::Awareness { .. } => {}
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notekpr_core::crypto::Purpose;
    use notekpr_core::engine::{VaultMeta, VaultReplica};
    use notekpr_core::keys::{AccountSecret, FIRST_DOC_EPOCH, VaultKey, VaultKeyring};

    #[test]
    fn only_a_revoked_session_ends_live_sync() {
        // Transient failures (a socket write, a key fetch) reconnect.
        assert!(matches!(
            after_session(Err(anyhow!("socket write failed"))),
            Next::Retry(_)
        ));
        let keys = anyhow!(crate::api::ApiError::Network("timed out".into()))
            .context("fetching vault keys");
        assert!(matches!(after_session(Err(keys)), Next::Retry(_)));
        assert!(matches!(
            after_session(Ok(Exit::Reconnect("closed".into()))),
            Next::Retry(_)
        ));
        assert!(matches!(after_session(Ok(Exit::Shutdown)), Next::Stop));
        assert!(matches!(
            after_session(Ok(Exit::Restarting)),
            Next::RetrySoon
        ));
        // Suspended: back when it ends, not before.
        assert!(matches!(
            after_session(Ok(Exit::Held(suspension(Some(90))))),
            Next::RetryAfter(h) if h.wait == Duration::from_secs(90) && h.suspended
        ));
        assert!(matches!(
            after_session(Err(Fatal("session revoked".into()).into())),
            Next::Fail(_)
        ));
    }

    #[test]
    fn a_restarting_server_is_retried_about_every_second() {
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        let frame = |code: u16| {
            Some(CloseFrame {
                code: CloseCode::from(code),
                reason: "".into(),
            })
        };
        assert!(matches!(closed(frame(CLOSE_RESTARTING)), Exit::Restarting));
        assert!(matches!(closed(frame(1000)), Exit::Reconnect(_)));
        assert!(matches!(closed(None), Exit::Reconnect(_)));

        let mut b = Backoff {
            attempt: 0,
            quick_until: None,
        };
        // A failure backs off further each time…
        let failures: Vec<Duration> = (0..4).map(|_| b.next()).collect();
        assert!(failures[3] >= Duration::from_secs(6), "{failures:?}");
        // …a restart is retried quickly, however often it takes.
        b.restarting();
        for _ in 0..10 {
            let d = b.next();
            assert!(
                (RESTART_RETRY..RESTART_RETRY + RESTART_SPREAD).contains(&d),
                "{d:?}"
            );
        }
        b.reset();
        assert!(b.next() >= Duration::from_millis(750));
    }

    #[test]
    fn document_key_epochs_are_not_mistaken_for_rotations() {
        let d = tempfile::tempdir().unwrap();
        let account = AccountSecret::generate();
        let meta = VaultMeta::named("T");
        let (req, ring) = notekpr_core::engine::new_vault(
            &account,
            "u1",
            &meta,
            1,
            &notekpr_core::engine::KemKeys::none(),
            false,
        )
        .unwrap();
        let key = Arc::new(crate::secrets::LocalKey::load_or_create(d.path()).unwrap());
        let store = crate::store::VaultStore::new(d.path().join("vaults"), key, &req.id).unwrap();
        let mut replica = VaultReplica::new(&req.id, Role::Owner, ring, meta);
        let mut doc = VaultKeyring::new(req.id.clone());
        doc.insert(FIRST_DOC_EPOCH, VaultKey(crypto::random_bytes::<32>()));
        replica.doc_keys.insert("shared".into(), doc);
        let v = crate::vault::Vault::new(store, replica, "u1", false);
        let shared = v
            .replica
            .encrypt_object(Purpose::Update, "shared", b"x")
            .unwrap();
        let plain = v
            .replica
            .encrypt_object(Purpose::Update, "plain", b"x")
            .unwrap();
        assert!(keys::is_doc_epoch(crypto::sym_epoch(&shared).unwrap()));
        // Keys we hold: nothing to fetch (this used to refetch every page).
        assert!(!missing_epoch(
            &v,
            [("shared", shared.as_slice()), ("plain", plain.as_slice())].into_iter()
        ));
        // A document key we lack, or a newer vault epoch: fetch.
        assert!(missing_epoch(
            &v,
            [("other", shared.as_slice())].into_iter()
        ));
        let mut rotated = plain.clone();
        rotated[1..5].copy_from_slice(&2u32.to_be_bytes());
        assert!(missing_epoch(
            &v,
            [("plain", rotated.as_slice())].into_iter()
        ));
    }
}
