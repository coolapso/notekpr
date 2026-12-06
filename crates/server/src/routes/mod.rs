pub mod admin;
pub mod agents;
pub mod attachments;
pub mod auth;
pub mod devices;
pub mod invitations;
pub mod me;
pub mod member_log;
pub mod oauth;
pub mod public;
pub mod shares;
pub mod sync;
pub mod users;
pub mod vaults;

use std::time::Instant;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::handler::HandlerWithoutStateExt;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use notekpr_core::protocol::InstanceSettings;
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::error::AppError;
use crate::ratelimit;
use crate::state::AppState;
use crate::ws;

/// Every response's Content-Security-Policy, unless it sets its own
/// ([`csp_forms_to`]). `form-action` stays last.
const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; \
img-src 'self' blob: data:; media-src 'self' blob:; font-src 'self'; connect-src 'self'; object-src 'none'; \
frame-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// [`CSP`], with the page's forms also allowed to go to `origin`: where a
/// form's answer sends the browser counts too (an app's loopback address,
/// after the page confirming its sign-in).
pub(crate) fn csp_forms_to(origin: &str) -> String {
    format!("{CSP} {origin}")
}

/// Whether a key sealed to a person or device fits (#77): a version 2 box
/// (hybrid KEM, `0x02 ‖ enc:1665 ‖ …`) up to 4 KiB, anything else (version
/// 1 boxes, 81 bytes for a key) up to 1 KiB, as before.
pub(crate) fn wrapped_key_fits(envelope: &[u8]) -> bool {
    match envelope.first() {
        None => false,
        Some(&notekpr_core::crypto::HPKE_VERSION_KEM) => envelope.len() <= 4096,
        Some(_) => envelope.len() <= 1024,
    }
}

/// The caller's ML-DSA key as stored, to check the second half of their
/// signature with (#79): one they send without having published their
/// post-quantum keys is refused.
pub(crate) async fn stored_ml_dsa(
    state: &AppState,
    user_id: &str,
) -> crate::error::AppResult<Vec<u8>> {
    Ok(crate::repo::users::pq_keys(&state.db, user_id)
        .await?
        .ok_or_else(|| crate::error::bad("publish your post-quantum keys first"))?
        .ml_dsa_public)
}

/// The key to check a signature's second half with, when one came
/// ([`stored_ml_dsa`]). Without one, Ed25519 alone, even for an account
/// with post-quantum keys: where only the server knows them, a missing half
/// is refused only from the next release on (#84).
pub(crate) async fn ml_dsa_if_signed(
    state: &AppState,
    user_id: &str,
    pq_signature: Option<&[u8]>,
) -> crate::error::AppResult<Option<Vec<u8>>> {
    match pq_signature {
        Some(_) => Ok(Some(stored_ml_dsa(state, user_id).await?)),
        None => Ok(None),
    }
}

async fn api_not_found() -> AppError {
    AppError::NotFound
}

/// What a request body carries that its size limit follows: the instance
/// settings at the time of the request, as they change while the server
/// runs ([`body_limit`]).
#[derive(Clone, Copy)]
enum Carries {
    /// Updates (`max_update_kb` each, base64), several to a push.
    Updates,
    /// A snapshot (`max_snapshot_kb`, base64).
    Snapshot,
    /// An attachment's bytes (`max_attachment_mb`).
    Attachment,
    /// A vault key's rotation: a box for every member and for every person
    /// each shared note is shared with, sealed to KEM keys (#77) ~1.7 KB
    /// each, with every shared note's metadata.
    Rotation,
}

impl Carries {
    fn max_body(self, s: &InstanceSettings) -> usize {
        // Base64 in JSON, with room for the rest of the request.
        let b64 = |n: u64| (n as usize) * 4 / 3 + 64 * 1024;
        match self {
            Carries::Updates => b64(s.max_update_bytes()).max(16 * 1024 * 1024),
            Carries::Snapshot => b64(s.max_snapshot_bytes()),
            Carries::Attachment => s.max_attachment_bytes() as usize + 64 * 1024,
            Carries::Rotation => ROTATION_BODY_BYTES,
        }
    }
}

/// [`Carries::Rotation`]'s limit: a vault of 50 members with 300 people its
/// notes are shared with is ~350 boxes, ~0.8 MiB of JSON before the notes'
/// metadata (at most 16 KiB each).
const ROTATION_BODY_BYTES: usize = 8 * 1024 * 1024;

/// The largest request body the server takes, by today's settings: what a
/// change without a `Content-Length` counts against the write allowance
/// (`person_limits.rs`).
pub(crate) fn largest_body(s: &InstanceSettings) -> usize {
    [
        Carries::Updates,
        Carries::Snapshot,
        Carries::Attachment,
        Carries::Rotation,
    ]
    .iter()
    .map(|c| c.max_body(s))
    .max()
    .unwrap_or_default()
}

/// Bound the request body by today's settings (the handlers check the
/// sizes inside it too).
async fn body_limit(
    State((state, carries)): State<(AppState, Carries)>,
    mut req: Request,
    next: Next,
) -> Response {
    DefaultBodyLimit::max(carries.max_body(&state.instance.settings())).apply(&mut req);
    next.run(req).await
}

/// Which routes a server has besides the API's core ([`router`] has them
/// all). Only this crate chooses: the server's program serves everything;
/// the desktop app's own server (`crate::embedded`) leaves out every way
/// to sign in, agents and administration.
#[derive(Clone, Copy)]
pub(crate) struct Mount {
    /// Signing in: OIDC, the exchange, development mode, device grants and
    /// agents' tokens.
    pub login: bool,
    pub agents: bool,
    pub admin: bool,
}

impl Mount {
    const ALL: Mount = Mount {
        login: true,
        agents: true,
        admin: true,
    };
    pub(crate) const NONE: Mount = Mount {
        login: false,
        agents: false,
        admin: false,
    };
}

pub fn router(state: AppState) -> Router {
    routes(state, Mount::ALL)
}

pub(crate) fn routes(state: AppState, mount: Mount) -> Router {
    let cfg = &state.config;
    let limit = |carries| from_fn_with_state((state.clone(), carries), body_limit);

    let login = Router::new()
        .route("/auth/oidc/start", get(auth::oidc_start))
        .route("/auth/oidc/callback", get(auth::oidc_callback))
        .route(
            "/auth/oidc/app",
            get(auth::app_confirm_page).post(auth::app_confirm),
        )
        .route("/auth/exchange", post(auth::exchange))
        .route("/auth/dev-login", post(auth::dev_login))
        .route(
            "/oauth/device_authorization",
            post(oauth::device_authorization),
        )
        .route("/oauth/token", post(oauth::token))
        // Looking up and approving device codes is limited like logins, so
        // codes can't be guessed.
        .route("/oauth/device", get(oauth::device_lookup))
        .route("/oauth/device/decision", post(oauth::device_decision))
        .layer(from_fn_with_state(state.clone(), ratelimit::auth_limit));

    let agents = Router::new()
        .route("/agents", get(agents::list).post(agents::create))
        .route("/agents/{id}", delete(agents::delete))
        .route("/agents/{id}/credentials", post(agents::create_credential))
        .route(
            "/agents/{id}/credentials/{client_id}",
            delete(agents::revoke_credential),
        );

    let admin = Router::new()
        .route("/admin/users", get(admin::users))
        .route("/admin/users/{id}", patch(admin::update_user))
        .route("/admin/stats", get(admin::stats))
        .route("/admin/vaults", get(admin::vaults))
        .route("/admin/vaults/{id}", patch(admin::update_vault))
        .route(
            "/admin/public/{id}",
            get(admin::public_link).delete(admin::take_down_public_link),
        )
        .route(
            "/admin/settings",
            get(admin::settings).patch(admin::update_settings),
        )
        .route(
            "/admin/clients",
            get(admin::clients).post(admin::create_client),
        )
        .route(
            "/admin/clients/{id}",
            patch(admin::update_client).delete(admin::delete_client),
        )
        .route("/admin/clients/{id}/tokens", post(admin::create_token))
        .route(
            "/admin/clients/{id}/tokens/{token_id}",
            delete(admin::delete_token),
        );

    let mut api = Router::new()
        .route("/info", get(auth::info))
        .route("/auth/logout", post(auth::logout))
        .route("/me", get(me::me).delete(me::delete_account))
        .route("/me/account-key", put(me::setup_account_key))
        .route("/me/recovery", get(me::get_recovery).put(me::put_recovery))
        .route("/me/prefs", get(me::get_prefs).put(me::put_prefs))
        .route("/me/session/device", put(me::bind_session_device))
        .route("/me/sessions", get(auth::list_sessions))
        .route("/me/sessions/{id}", delete(auth::delete_session))
        .route("/me/audit", get(me::my_audit))
        .route("/me/export", get(me::export))
        .route("/me/pq-keys", put(me::put_pq_keys))
        .route("/devices", get(devices::list).post(devices::register))
        .route(
            "/devices/{id}",
            patch(devices::rename).delete(devices::revoke),
        )
        .route("/devices/{id}/envelope", get(devices::envelope))
        .route("/devices/{id}/activate", post(devices::activate))
        .route("/devices/{id}/kem", put(devices::upgrade_kem))
        .route("/users/search", get(users::search))
        .route("/users/{id}", get(users::get_user))
        .route("/users/{id}/pq-keys", get(users::pq_keys))
        .route("/vaults", get(vaults::list).post(vaults::create))
        .route(
            "/vaults/{v}",
            get(vaults::get)
                .patch(vaults::update)
                .delete(vaults::delete),
        )
        .route("/vaults/{v}/keys", get(vaults::keys))
        .route(
            "/vaults/{v}/log",
            get(member_log::log).post(member_log::append),
        )
        .route("/vaults/{v}/keys/grant", post(vaults::grant_keys))
        .route("/vaults/{v}/keys/own", put(vaults::put_own_keys))
        .route("/vaults/{v}/pq-keys", get(vaults::members_pq_keys))
        .route(
            "/vaults/{v}/keys/rotate",
            post(vaults::rotate_keys).layer(limit(Carries::Rotation)),
        )
        .route(
            "/vaults/{v}/members",
            get(vaults::members).post(vaults::add_member),
        )
        .route(
            "/vaults/{v}/members/{u}",
            patch(vaults::update_member)
                .delete(vaults::remove_member)
                .layer(limit(Carries::Rotation)),
        )
        .route("/vaults/{v}/audit", get(vaults::audit))
        .route("/vaults/{v}/invitations", post(invitations::create))
        .route("/vaults/{v}/invitations/{id}", delete(invitations::cancel))
        .route("/invitations", get(invitations::list))
        .route("/invitations/{id}/accept", post(invitations::accept))
        .route(
            "/invitations/{id}/pq-signature",
            put(invitations::set_pq_signature),
        )
        .route("/invitations/{id}/decline", post(invitations::decline))
        .route("/vaults/{v}/changes", get(sync::changes))
        .route(
            "/vaults/{v}/updates",
            post(sync::push).layer(limit(Carries::Updates)),
        )
        .route(
            "/vaults/{v}/objects/{o}",
            get(sync::object).delete(sync::purge),
        )
        .route(
            "/vaults/{v}/objects/{o}/snapshots",
            get(sync::list_snapshots)
                .post(sync::create_snapshot)
                .layer(limit(Carries::Snapshot)),
        )
        .route(
            "/vaults/{v}/objects/{o}/snapshots/{id}",
            get(sync::get_snapshot),
        )
        .route("/vaults/{v}/objects/{o}/restore", post(sync::restore))
        .route("/vaults/{v}/purged", get(sync::purged))
        .route("/vaults/{v}/objects/{o}/changes", get(sync::object_changes))
        .route("/vaults/{v}/objects/{o}/keys", get(shares::object_keys))
        .route(
            "/vaults/{v}/objects/{o}/keys/own",
            put(shares::put_own_keys),
        )
        .route(
            "/vaults/{v}/objects/{o}/keys/signatures",
            put(shares::sign_grants),
        )
        .route(
            "/vaults/{v}/objects/{o}/key",
            put(shares::set_key).layer(limit(Carries::Snapshot)),
        )
        .route("/vaults/{v}/objects/{o}/meta", put(shares::set_meta))
        .route(
            "/vaults/{v}/objects/{o}/shares",
            get(shares::list).post(shares::add),
        )
        .route(
            "/vaults/{v}/objects/{o}/shares/{u}",
            patch(shares::update).delete(shares::remove),
        )
        .route("/shares", get(shares::shared_with_me))
        .route(
            "/vaults/{v}/objects/{o}/public",
            post(public::create).delete(public::delete),
        )
        .route("/vaults/{v}/public", get(public::list))
        .route("/public/{id}", get(public::read))
        .route(
            "/public/{id}/copy",
            put(public::put_copy).layer(limit(Carries::Snapshot)),
        )
        .route(
            "/public/{id}/files/{file}",
            put(public::put_file)
                .layer(limit(Carries::Attachment))
                .get(public::read_file),
        )
        .route(
            "/vaults/{v}/attachments/{id}",
            put(attachments::put)
                .layer(limit(Carries::Attachment))
                .get(attachments::get)
                .delete(attachments::delete),
        )
        .route(
            "/vaults/{v}/attachments/{id}/restore",
            post(attachments::restore),
        )
        .route("/ws", get(ws::handler));
    if mount.login {
        api = api.merge(login);
    }
    if mount.agents {
        api = api.merge(agents);
    }
    if mount.admin {
        api = api.merge(admin);
    }
    let api = api
        .route_layer(from_fn_with_state(state.clone(), read_only_guard))
        // (Before the read-only check: the server taking over reads the
        // settings again first.)
        .route_layer(from_fn_with_state(state.clone(), writer_guard))
        // (Before the read-only check: an app too old for the server can't
        // be told anything else.)
        .route_layer(from_fn_with_state(
            state.clone(),
            crate::apps::require_current,
        ))
        .fallback(api_not_found)
        .layer(from_fn_with_state(state.clone(), ratelimit::api_limit))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        // Outermost: preflights are answered before rate limits and guards.
        .layer(app_cors());

    let mut app = Router::new()
        .nest("/api/v1", api)
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics));

    app = match &cfg.web_dir {
        Some(dir) => {
            // The client's page for every address that isn't one of its
            // files, "/" and "/index.html" too: with the public URL in its
            // link previews' addresses (page.rs).
            let page = crate::page::Page::new(dir.join("index.html"), &cfg.public_url());
            let serve_page = move || {
                let page = page.clone();
                async move { page.respond().await }
            };
            let spa = ServeDir::new(dir)
                .append_index_html_on_directories(false)
                .fallback(serve_page.clone().into_service());
            app.route("/index.html", get(serve_page)).fallback_service(
                tower::ServiceBuilder::new()
                    .layer(SetResponseHeaderLayer::if_not_present(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("no-cache"),
                    ))
                    .service(spa),
            )
        }
        None => app.fallback(|| async { (StatusCode::NOT_FOUND, "notekpr server (API only)") }),
    };

    let hsts = cfg.public_url.starts_with("https://");
    let mut app = app
        // The CSP and the referrer policy only where a response hasn't set
        // its own (the page confirming an app's sign-in: auth.rs,
        // `app_confirm_page`).
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static(
                "camera=(), microphone=(), geolocation=(), interest-cohort=()",
            ),
        ));
    if hsts {
        app = app.layer(SetResponseHeaderLayer::overriding(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        ));
    }
    app.layer(CompressionLayer::new())
        .layer(from_fn(public_pages))
        .layer(from_fn(observe))
        .with_state(state)
}

/// Public notes' pages (`/p/…`, docs/protocol.md §5.7) are for whoever has
/// the link, not for search engines.
async fn public_pages(req: Request, next: Next) -> Response {
    let public = req
        .uri()
        .path()
        .starts_with(notekpr_core::public::PAGE_PREFIX);
    let mut resp = next.run(req).await;
    if public {
        resp.headers_mut().insert(
            HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex, nofollow"),
        );
    }
    resp
}

/// What still works while the server is read-only, besides reading:
/// signing in and out, devices, revoking access (sessions, devices,
/// agents, public links), and administration (which turns read-only off). Everything else
/// that changes something is refused, new routes included until they are
/// added here. Sync pushes over the WebSocket are refused in `sync::push`.
const WRITABLE_WHEN_READ_ONLY: &[(&str, &str)] = &[
    ("POST", "/auth/exchange"),
    ("POST", "/auth/oidc/app"),
    ("POST", "/auth/dev-login"),
    ("POST", "/auth/logout"),
    ("POST", "/oauth/device_authorization"),
    ("POST", "/oauth/token"),
    ("POST", "/oauth/device/decision"),
    ("PUT", "/me/account-key"),
    ("PUT", "/me/recovery"),
    ("PUT", "/me/prefs"),
    ("PUT", "/me/session/device"),
    ("DELETE", "/me/sessions/{id}"),
    ("POST", "/devices"),
    ("PATCH", "/devices/{id}"),
    ("DELETE", "/devices/{id}"),
    ("POST", "/devices/{id}/activate"),
    ("DELETE", "/agents/{id}"),
    ("DELETE", "/agents/{id}/credentials/{client_id}"),
    ("DELETE", "/vaults/{v}/objects/{o}/public"),
    ("PATCH", "/admin/users/{id}"),
    ("PATCH", "/admin/vaults/{id}"),
    ("DELETE", "/admin/public/{id}"),
    ("PATCH", "/admin/settings"),
    ("POST", "/admin/clients"),
    ("PATCH", "/admin/clients/{id}"),
    ("DELETE", "/admin/clients/{id}"),
    ("POST", "/admin/clients/{id}/tokens"),
    ("DELETE", "/admin/clients/{id}/tokens/{token_id}"),
];

/// Changes go to the server that writes to the database (`writer.rs`):
/// one waiting to take over holds them until it does, at most a few
/// seconds, and one handing over takes no new ones; both then say to try
/// again, before anything was done. Handing over waits for those admitted.
/// (Live connections wait the same way: `ws::handler`.)
async fn writer_guard(
    State(state): State<AppState>,
    matched: Option<axum::extract::MatchedPath>,
    req: Request,
    next: Next,
) -> Response {
    let path = matched.as_ref().map(|m| m.as_str()).unwrap_or_default();
    let path = path.strip_prefix("/api/v1").unwrap_or(path);
    if req.method().is_safe() && !CHANGING_GETS.contains(&path) {
        return next.run(req).await;
    }
    match state.write_lock.admit().await {
        Ok(admitted) => {
            let resp = next.run(req).await;
            drop(admitted);
            resp
        }
        Err(e) => e.into_response(),
    }
}

/// `GET` routes that change something a retry needs untouched: the sign-in
/// callback uses up its login (once only) before it makes the session, and
/// starting a sign-in stores its state.
const CHANGING_GETS: &[&str] = &["/auth/oidc/start", "/auth/oidc/callback"];

/// The desktop app's page origins (Tauri's: `tauri://localhost` on Linux
/// and macOS, `http(s)://tauri.localhost` on Windows). Its files ship
/// inside the app, so it calls the API from there; no web page can have
/// these origins. The API takes bearer tokens, never cookies, so no
/// credentials are allowed either.
pub(crate) const APP_ORIGINS: [&str; 3] = [
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

/// CORS for the desktop app ([`APP_ORIGINS`]), nothing for other origins.
fn app_cors() -> tower_http::cors::CorsLayer {
    use tower_http::cors::{AllowOrigin, CorsLayer};
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(APP_ORIGINS.map(HeaderValue::from_static)))
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::PATCH,
            axum::http::Method::DELETE,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            HeaderName::from_static(notekpr_core::protocol::APP_HEADER),
        ])
        // Read on `503 restarting`.
        .expose_headers([header::RETRY_AFTER])
        .max_age(std::time::Duration::from_secs(600))
}

/// Refuse changes while the server is read-only (`instance.rs`).
async fn read_only_guard(
    State(state): State<AppState>,
    matched: Option<axum::extract::MatchedPath>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(why) = state.instance.read_only()
        && !req.method().is_safe()
    {
        let path = matched.as_ref().map(|m| m.as_str()).unwrap_or_default();
        if refused_when_read_only(req.method().as_str(), path) {
            return AppError::ReadOnly(why).into_response();
        }
    }
    next.run(req).await
}

/// Whether read-only mode refuses a request that isn't a `GET` (`path`: the
/// route's, as `MatchedPath` has it): everything but what
/// [`WRITABLE_WHEN_READ_ONLY`] lists. The write allowance counts the same
/// ones, but deletions (`person_limits.rs`).
pub(crate) fn refused_when_read_only(method: &str, path: &str) -> bool {
    let path = path.strip_prefix("/api/v1").unwrap_or(path);
    !WRITABLE_WHEN_READ_ONLY.contains(&(method, path))
}

/// Request logging and metrics. Only method, path and status are recorded:
/// query strings (which can carry login codes) and bodies are never logged.
async fn observe(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let start = Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let elapsed = start.elapsed();
    let class = format!("{}xx", status / 100);
    metrics::counter!("notekpr_http_requests_total", "method" => method.to_string(), "status" => class).increment(1);
    metrics::histogram!("notekpr_http_request_duration_seconds").record(elapsed.as_secs_f64());
    let quiet = matches!(path.as_str(), "/healthz" | "/readyz" | "/metrics");
    let path = redact_path(&path);
    if quiet {
        tracing::debug!(%method, path, status, ms = elapsed.as_millis() as u64, "request");
    } else if status >= 500 {
        tracing::warn!(%method, path, status, ms = elapsed.as_millis() as u64, "request");
    } else {
        tracing::info!(%method, path, status, ms = elapsed.as_millis() as u64, "request");
    }
    resp
}

/// Collapse ids in paths so logs show route shapes rather than identifiers.
/// Whether key `envelopes` and the people deliberately left `without` one
/// are, together, exactly `need` — each person once, never in both.
pub(crate) fn covers_exactly(
    need: &std::collections::HashSet<String>,
    envelopes: &[notekpr_core::protocol::KeyEnvelope],
    without: &[String],
) -> bool {
    let mut seen = std::collections::HashSet::new();
    envelopes
        .iter()
        .map(|e| &e.user_id)
        .chain(without)
        .all(|u| need.contains(u) && seen.insert(u))
        && seen.len() == need.len()
}

fn redact_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            let id_like =
                seg.len() >= 16 && seg.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
            if id_like { ":id" } else { seg }
        })
        .collect::<Vec<_>>()
        .join("/")
}

async fn healthz() -> &'static str {
    "ok"
}

/// Ready while it can answer: also while waiting to take over writing (an
/// update starts the next version next to this one, and stops this one
/// once that is ready), no longer once it hands over.
async fn readyz(State(state): State<AppState>) -> Response {
    if state.write_lock.stopping() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "handing over to the next server",
        )
            .into_response();
    }
    if crate::db::ping(&state.db).await {
        (StatusCode::OK, "ready").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "database unavailable").into_response()
    }
}

async fn metrics(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(handle) = &state.metrics else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(expected) = &state.config.metrics_token {
        let ok = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|t| {
                use subtle::ConstantTimeEq;
                t.as_bytes().ct_eq(expected.as_bytes()).into()
            });
        if !ok {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    metrics::gauge!("notekpr_ws_connected_users").set(state.hub.connected_users() as f64);
    crate::process::record();
    (
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        handle.render(),
    )
        .into_response()
}
