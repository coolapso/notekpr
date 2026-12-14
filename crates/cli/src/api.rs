//! Typed HTTP client for the server's REST API (`docs/protocol.md`).
//!
//! Handles bearer authentication for both session tokens (people) and
//! short-lived OAuth client-credentials tokens (agents, refreshed
//! automatically before they expire or after a 401). Tokens are never logged.

use std::path::PathBuf;
use std::time::Duration;

use notekpr_core::protocol::*;
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// The server answered with an error status.
    #[error("{message} (HTTP {status})")]
    Status {
        status: u16,
        code: String,
        message: String,
        /// Its `Retry-After`, in seconds.
        retry_after: Option<u64>,
    },
    #[error("cannot reach the server: {0}")]
    Network(String),
    #[error("unexpected response from the server: {0}")]
    Decode(String),
    #[error("{0}")]
    Auth(String),
}

impl ApiError {
    pub fn status(&self) -> Option<u16> {
        match self {
            ApiError::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn is_network(&self) -> bool {
        matches!(self, ApiError::Network(_))
    }

    /// The server sent the request elsewhere (with
    /// [`Api::without_redirects`]: not followed).
    pub fn is_redirect(&self) -> bool {
        self.status().is_some_and(|s| (300..400).contains(&s))
    }

    /// The server cannot be used right now: unreachable, or answering with a
    /// server error (a reverse proxy's 502/503/504 while it restarts). Work
    /// offline and retry later, as for a network failure.
    pub fn is_offline(&self) -> bool {
        self.is_network() || self.status().is_some_and(|s| (500..600).contains(&s))
    }

    /// The server refuses changes for now (read-only mode, or its storage
    /// is full): keep them and send them when it accepts changes again.
    pub fn is_read_only(&self) -> bool {
        matches!(self, ApiError::Status { status: 503, code, .. } if code == notekpr_core::protocol::ERROR_READ_ONLY)
    }

    /// The vault is full: keep the change and send it once it has room.
    pub fn is_vault_full(&self) -> bool {
        matches!(self, ApiError::Status { code, .. } if code == notekpr_core::protocol::ERROR_VAULT_FULL)
    }

    /// The server holds this person's changes back for a while — their
    /// daily write allowance is used up, or their account is suspended —:
    /// for how long. Keep them, and send nothing before then.
    pub fn held(&self) -> Option<Held> {
        match self {
            ApiError::Status {
                status: 429,
                code,
                retry_after,
                ..
            } if code == notekpr_core::protocol::ERROR_WRITE_LIMIT
                || code == notekpr_core::protocol::ERROR_SUSPENDED =>
            {
                Some(Held {
                    wait: Duration::from_secs(retry_after.unwrap_or(60).max(1)),
                    suspended: code == notekpr_core::protocol::ERROR_SUSPENDED,
                })
            }
            _ => None,
        }
    }

    /// The server needs a newer version of this app: it says so; unsent
    /// changes are kept.
    pub fn is_update_required(&self) -> bool {
        matches!(self, ApiError::Status { code, .. } if code == ERROR_UPDATE_REQUIRED)
    }

    /// An instance limit refused something new (a vault, an agent, a quick
    /// note).
    pub fn is_limit_reached(&self) -> bool {
        matches!(self, ApiError::Status { code, .. } if code == notekpr_core::protocol::ERROR_LIMIT_REACHED)
    }

    /// The server's explanation, or the error itself.
    pub fn message(&self) -> String {
        match self {
            ApiError::Status { message, .. } => message.clone(),
            e => e.to_string(),
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        self.status() == Some(401)
    }

    pub fn is_not_found(&self) -> bool {
        self.status() == Some(404)
    }

    /// The server says this device was removed from the account (not just
    /// any 404, which a misrouted proxy can produce too).
    pub fn is_device_revoked(&self) -> bool {
        matches!(self, ApiError::Status { status: 404, code, .. } if code == "device_revoked")
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

/// Changes the server holds back ([`ApiError::held`]): for how long, and
/// whether because the account is suspended (else the daily write
/// allowance is used up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub wait: Duration,
    pub suspended: bool,
}

/// Changes held back are tried again after this long at most, even if the
/// server said later: an administrator may give more room, or lift a
/// suspension, meanwhile.
const HELD_RETRY: Duration = Duration::from_secs(15 * 60);

impl Held {
    /// When to try again: when the server said, or sooner ([`HELD_RETRY`]).
    pub fn retry_in(&self) -> Duration {
        self.wait.min(HELD_RETRY)
    }

    /// What is said of changes held back: why, and when they go.
    pub fn explain(&self, changes: usize) -> String {
        let why = if self.suspended {
            "your account on this server is suspended for now"
        } else {
            "you have changed as much as this server allows for now"
        };
        format!(
            "{why}: {changes} change(s) are kept here and uploaded in {}",
            about(self.wait)
        )
    }
}

/// A wait in words: "about 3 h 20 min", "about 12 min", "a minute".
pub fn about(d: Duration) -> String {
    let min = d.as_secs().div_ceil(60);
    match (min / 60, min % 60) {
        (0, 0 | 1) => "a minute".into(),
        (0, m) => format!("about {m} min"),
        (h, 0) => format!("about {h} h"),
        (h, m) => format!("about {h} h {m} min"),
    }
}

/// How requests are authenticated.
#[derive(Clone, Debug)]
pub enum Credentials {
    None,
    /// A session token (dev login, device grant).
    Session(String),
    /// Agent client credentials; the secret is re-read from its file whenever
    /// a fresh access token is needed.
    Agent {
        client_id: String,
        secret_file: PathBuf,
    },
}

/// Outcome of one device-grant poll.
pub enum DevicePoll {
    Pending,
    SlowDown,
    Denied,
    Expired,
    Token(TokenResponse),
}

pub struct Api {
    server: String,
    base: String,
    http: reqwest::Client,
    creds: Credentials,
    /// Cached agent access token and its expiry (Unix ms).
    agent_token: Mutex<Option<(String, i64)>>,
}

fn net(e: reqwest::Error) -> ApiError {
    // reqwest errors can include the URL; never include query strings or bodies.
    let kind = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "connection failed"
    } else if e.is_request() {
        "request failed"
    } else {
        "transport error"
    };
    ApiError::Network(kind.to_string())
}

pub fn read_secret_file(path: &std::path::Path) -> Result<String, ApiError> {
    let s = std::fs::read_to_string(path).map_err(|e| {
        ApiError::Auth(format!(
            "cannot read the client secret file {}: {e}",
            path.display()
        ))
    })?;
    let s = s.trim().to_string();
    if s.is_empty() {
        return Err(ApiError::Auth(format!(
            "the client secret file {} is empty",
            path.display()
        )));
    }
    Ok(s)
}

/// What this app says it is in [`APP_HEADER`] and the WebSocket's `auth`
/// message.
pub fn app() -> String {
    app_id("cli")
}

impl Api {
    /// `server` is the origin as stored in the profile (see `normalize_server_url`).
    pub fn new(server: &str, creds: Credentials) -> ApiResult<Api> {
        Api::build(server, creds, reqwest::redirect::Policy::default())
    }

    /// For an address the person has only just given (the desktop app's
    /// *Add an account*): contacted there only. A redirect is an error
    /// ([`ApiError::is_redirect`]), never followed to an address they
    /// didn't approve.
    pub fn without_redirects(server: &str, creds: Credentials) -> ApiResult<Api> {
        Api::build(server, creds, reqwest::redirect::Policy::none())
    }

    fn build(
        server: &str,
        creds: Credentials,
        redirects: reqwest::redirect::Policy,
    ) -> ApiResult<Api> {
        let init = |e: &dyn std::fmt::Display| {
            ApiError::Network(format!("cannot initialise HTTP client: {e}"))
        };
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            APP_HEADER,
            reqwest::header::HeaderValue::from_str(&app()).map_err(|e| init(&e))?,
        );
        let http = reqwest::Client::builder()
            .user_agent(format!("notekpr-cli/{}", notekpr_core::VERSION))
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .redirect(redirects)
            .build()
            .map_err(|e| init(&e))?;
        Ok(Api {
            server: server.trim_end_matches('/').to_string(),
            base: format!("{}{}", server.trim_end_matches('/'), API_PREFIX),
            http,
            creds,
            agent_token: Mutex::new(None),
        })
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn ws_url(&self) -> String {
        let rest = self
            .base
            .strip_prefix("https://")
            .map(|r| format!("wss://{r}"));
        rest.unwrap_or_else(|| self.base.replacen("http://", "ws://", 1)) + "/ws"
    }

    pub fn credentials(&self) -> &Credentials {
        &self.creds
    }

    /// The bearer token to use now, refreshing agent tokens when needed.
    pub async fn token(&self) -> ApiResult<String> {
        match &self.creds {
            Credentials::None => Err(ApiError::Auth("not signed in".into())),
            Credentials::Session(t) => Ok(t.clone()),
            Credentials::Agent {
                client_id,
                secret_file,
            } => {
                let mut cache = self.agent_token.lock().await;
                if let Some((t, exp)) = &*cache
                    && *exp - notekpr_core::now_ms() > 60_000
                {
                    return Ok(t.clone());
                }
                let secret = zeroize::Zeroizing::new(read_secret_file(secret_file)?);
                let tok = self.client_credentials(client_id, &secret).await?;
                let exp = notekpr_core::now_ms() + (tok.expires_in as i64) * 1000;
                *cache = Some((tok.access_token.clone(), exp));
                Ok(tok.access_token)
            }
        }
    }

    /// Forget a cached agent token (after the server rejected it).
    pub async fn invalidate_token(&self) {
        *self.agent_token.lock().await = None;
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Body<'_>,
    ) -> ApiResult<reqwest::Response> {
        let mut retried = false;
        let mut waited = Duration::ZERO;
        loop {
            let token = self.token().await?;
            let mut req = self
                .http
                .request(method.clone(), self.url(path))
                .bearer_auth(&token);
            req = match &body {
                Body::None => req,
                Body::Json(v) => req.json(v),
                Body::Bytes(b) => req
                    .header("content-type", "application/octet-stream")
                    .body(b.to_vec()),
            };
            let resp = req.send().await.map_err(net)?;
            if wait_to_retry(&resp, &mut waited).await {
                continue;
            }
            if resp.status() == StatusCode::UNAUTHORIZED
                && matches!(self.creds, Credentials::Agent { .. })
                && !retried
            {
                // The agent token may have expired early or been rotated.
                self.invalidate_token().await;
                retried = true;
                continue;
            }
            return check(resp).await;
        }
    }

    /// Send an unauthenticated request (sign-in), again while the server
    /// says the same request works a moment later, as [`Self::send`] does.
    async fn send_unauthenticated(
        &self,
        req: impl Fn() -> reqwest::RequestBuilder,
    ) -> ApiResult<reqwest::Response> {
        let mut waited = Duration::ZERO;
        loop {
            let resp = req().send().await.map_err(net)?;
            if !wait_to_retry(&resp, &mut waited).await {
                return Ok(resp);
            }
        }
    }

    pub async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> ApiResult<T> {
        let body = match body {
            Some(b) => {
                Body::Json(serde_json::to_value(b).map_err(|e| ApiError::Decode(e.to_string()))?)
            }
            None => Body::None,
        };
        let resp = self.send(method, path, body).await?;
        decode(resp).await
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
        self.request(Method::GET, path, None::<&()>).await
    }

    pub async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> ApiResult<T> {
        self.request(Method::POST, path, Some(body)).await
    }

    /// `POST` without a body (e.g. undoing a deletion).
    pub async fn post_empty(&self, path: &str) -> ApiResult<()> {
        self.request(Method::POST, path, None::<&()>).await
    }

    pub async fn put<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> ApiResult<T> {
        self.request(Method::PUT, path, Some(body)).await
    }

    pub async fn patch<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> ApiResult<T> {
        self.request(Method::PATCH, path, Some(body)).await
    }

    pub async fn delete(&self, path: &str) -> ApiResult<()> {
        self.request(Method::DELETE, path, None::<&()>).await
    }

    /// `DELETE` with a JSON body (e.g. a membership log entry).
    pub async fn delete_with<B: Serialize>(&self, path: &str, body: &B) -> ApiResult<()> {
        self.request(Method::DELETE, path, Some(body)).await
    }

    pub async fn get_bytes(&self, path: &str) -> ApiResult<Vec<u8>> {
        let resp = self.send(Method::GET, path, Body::None).await?;
        Ok(resp.bytes().await.map_err(net)?.to_vec())
    }

    pub async fn put_bytes(&self, path: &str, data: &[u8]) -> ApiResult<()> {
        self.send(Method::PUT, path, Body::Bytes(data)).await?;
        Ok(())
    }

    // ------------------------------------------------------------ unauthenticated

    pub async fn info(&self) -> ApiResult<ServerInfo> {
        let resp = self.http.get(self.url("/info")).send().await.map_err(net)?;
        decode(check(resp).await?).await
    }

    pub async fn dev_login(&self, username: &str) -> ApiResult<SessionResponse> {
        let req = DevLoginRequest {
            username: username.to_string(),
            display_name: None,
        };
        let resp = self
            .send_unauthenticated(|| self.http.post(self.url("/auth/dev-login")).json(&req))
            .await?;
        decode(check(resp).await?).await
    }

    /// Swap a one-time sign-in code for a session; an app's code needs the
    /// verifier of the challenge it started with (protocol.md §3, "Apps").
    pub async fn exchange(
        &self,
        code: &str,
        code_verifier: Option<&str>,
    ) -> ApiResult<SessionResponse> {
        let req = ExchangeRequest {
            code: code.to_string(),
            code_verifier: code_verifier.map(str::to_string),
        };
        let resp = self
            .send_unauthenticated(|| self.http.post(self.url("/auth/exchange")).json(&req))
            .await?;
        decode(check(resp).await?).await
    }

    pub async fn device_authorization(
        &self,
        client_name: &str,
    ) -> ApiResult<DeviceAuthorizationResponse> {
        let resp = self
            .send_unauthenticated(|| {
                self.http
                    .post(self.url("/oauth/device_authorization"))
                    .form(&[("client_id", "notekpr-cli"), ("client_name", client_name)])
            })
            .await?;
        decode(check(resp).await?).await
    }

    pub async fn poll_device_token(&self, device_code: &str) -> ApiResult<DevicePoll> {
        let resp = self
            .send_unauthenticated(|| {
                self.http.post(self.url("/oauth/token")).form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", device_code),
                ])
            })
            .await?;
        if resp.status().is_success() {
            return Ok(DevicePoll::Token(decode(resp).await?));
        }
        let status = resp.status().as_u16();
        let err: OAuthError = resp
            .json()
            .await
            .map_err(|e| ApiError::Decode(e.to_string()))?;
        Ok(match err.error.as_str() {
            "authorization_pending" => DevicePoll::Pending,
            "slow_down" => DevicePoll::SlowDown,
            "access_denied" => DevicePoll::Denied,
            "expired_token" => DevicePoll::Expired,
            other => {
                return Err(ApiError::Status {
                    status,
                    code: other.to_string(),
                    message: err.error_description.unwrap_or_else(|| other.to_string()),
                    retry_after: None,
                });
            }
        })
    }

    pub async fn client_credentials(
        &self,
        client_id: &str,
        client_secret: &str,
    ) -> ApiResult<TokenResponse> {
        let resp = self
            .send_unauthenticated(|| {
                self.http
                    .post(self.url("/oauth/token"))
                    .basic_auth(client_id, Some(client_secret))
                    .form(&[("grant_type", "client_credentials")])
            })
            .await?;
        if resp.status().is_success() {
            return decode(resp).await;
        }
        let status = resp.status().as_u16();
        let err: Option<OAuthError> = resp.json().await.ok();
        let code = err.map(|e| e.error).unwrap_or_else(|| "error".into());
        if code == ERROR_UPDATE_REQUIRED {
            return Err(ApiError::Status {
                status,
                code,
                message: update_required_message("this server needs a newer version of notekpr"),
                retry_after: None,
            });
        }
        Err(ApiError::Auth(if code == "invalid_client" {
            "the server rejected the agent credentials (wrong, revoked or rotated client secret)"
                .into()
        } else {
            format!("token request failed: {code} (HTTP {status})")
        }))
    }

    // ------------------------------------------------------------ common calls

    pub async fn me(&self) -> ApiResult<MeResponse> {
        self.get("/me").await
    }

    pub async fn vaults(&self) -> ApiResult<Vec<VaultInfo>> {
        self.get("/vaults").await
    }

    pub async fn vault(&self, v: &str) -> ApiResult<VaultInfo> {
        self.get(&format!("/vaults/{v}")).await
    }

    pub async fn vault_keys(&self, v: &str) -> ApiResult<VaultKeysResponse> {
        self.get(&format!("/vaults/{v}/keys")).await
    }

    pub async fn members(&self, v: &str) -> ApiResult<Vec<MemberInfo>> {
        self.get(&format!("/vaults/{v}/members")).await
    }

    pub async fn changes(
        &self,
        v: &str,
        since: i64,
        limit: i64,
        snapshots: bool,
    ) -> ApiResult<ChangesResponse> {
        self.get(&format!(
            "/vaults/{v}/changes?since={since}&limit={limit}&snapshots={snapshots}"
        ))
        .await
    }

    pub async fn push(&self, v: &str, updates: Vec<PushUpdate>) -> ApiResult<PushResponse> {
        self.post(&format!("/vaults/{v}/updates"), &PushRequest { updates })
            .await
    }

    pub async fn create_snapshot(
        &self,
        v: &str,
        o: &str,
        req: &CreateSnapshotRequest,
    ) -> ApiResult<SnapshotInfo> {
        self.post(&format!("/vaults/{v}/objects/{o}/snapshots"), req)
            .await
    }

    /// The person with this id. An answer for someone else is refused: what
    /// it holds would be used under the id asked for.
    pub async fn user(&self, id: &str) -> ApiResult<PublicUser> {
        asked_for(id, self.get(&format!("/users/{id}")).await?)
    }

    pub async fn search_users(&self, q: &str) -> ApiResult<Vec<PublicUser>> {
        let q: String = url::form_urlencoded::byte_serialize(q.as_bytes()).collect();
        self.get(&format!("/users/search?q={q}")).await
    }
}

/// `user` if it is the person asked for by `id` ([`Api::user`]).
fn asked_for(id: &str, user: PublicUser) -> ApiResult<PublicUser> {
    if user.id == id {
        Ok(user)
    } else {
        Err(ApiError::Decode(
            "it answered with someone else than asked for".into(),
        ))
    }
}

/// How long one request may keep waiting for the server's rate limit
/// (scripts and agents sending many commands), or for a server handing
/// over to its next version; then it fails as the `429` or `503` it got.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);

/// Whether to send a request again, having waited what `resp` says
/// ([`retry_after`]), as long as all the waiting stays within
/// [`MAX_RETRY_WAIT`].
async fn wait_to_retry(resp: &reqwest::Response, waited: &mut Duration) -> bool {
    let Some(wait) = retry_after(resp) else {
        return false;
    };
    if *waited + wait > MAX_RETRY_WAIT {
        return false;
    }
    // Rate limited, or the server handing over to its next version, before
    // it was handled: the same request, later.
    tracing::debug!(
        "{}; retrying in {} s",
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            "rate limited"
        } else {
            "the server is restarting"
        },
        wait.as_secs()
    );
    tokio::time::sleep(wait).await;
    *waited += wait;
    true
}

/// How long a `429` or `503` says to wait. Only a `Retry-After` means "the
/// same request will work then": the server limited the request's rate, or
/// is handing over to its next version (`restarting`), before handling it.
/// Other `429`s (a snapshot within its cooldown) are answers, not a busy
/// server; other `503`s (read-only mode, a proxy without a server) aren't
/// over in a moment. A wait longer than [`MAX_RETRY_WAIT`] (a write
/// allowance used up, a suspension: hours) isn't waited out: the request
/// fails with it at once.
fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    if !matches!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    ) {
        return None;
    }
    let secs: u64 = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(secs.max(1)))
}

enum Body<'a> {
    None,
    Json(serde_json::Value),
    Bytes(&'a [u8]),
}

/// What the CLI says when the server needs a newer version of it
/// ([`ERROR_UPDATE_REQUIRED`]), after what the server says.
pub fn update_required_message(server_says: &str) -> String {
    format!(
        "{server_says} (this is notekpr {}); local changes are kept",
        notekpr_core::VERSION
    )
}

async fn check(resp: reqwest::Response) -> ApiResult<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let code = status.as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok());
    let text = resp.text().await.unwrap_or_default();
    let (err, message) = match serde_json::from_str::<ApiError2>(&text) {
        Ok(e) if e.error == ERROR_UPDATE_REQUIRED => {
            let message = update_required_message(&e.message);
            (e.error, message)
        }
        Ok(e) => (e.error, e.message),
        Err(_) => (
            "http_error".to_string(),
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_string(),
        ),
    };
    Err(ApiError::Status {
        status: code,
        code: err,
        message,
        retry_after,
    })
}

#[derive(serde::Deserialize)]
struct ApiError2 {
    error: String,
    message: String,
}

async fn decode<T: DeserializeOwned>(resp: reqwest::Response) -> ApiResult<T> {
    let bytes = resp.bytes().await.map_err(net)?;
    let bytes: &[u8] = if bytes.is_empty() { b"null" } else { &bytes };
    serde_json::from_slice(bytes).map_err(|e| ApiError::Decode(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_for_someone_else_is_refused() {
        let user = |id: &str| PublicUser {
            id: id.into(),
            display_name: "Someone".into(),
            email: None,
            kind: notekpr_core::protocol::PrincipalKind::Human,
            account_key: None,
        };
        assert_eq!(asked_for("bob", user("bob")).unwrap().id, "bob");
        assert!(matches!(
            asked_for("bob", user("mallory")),
            Err(ApiError::Decode(_))
        ));
    }

    fn answer(status: u16, body: &str) -> reqwest::Response {
        reqwest::Response::from(
            http::Response::builder()
                .status(status)
                .body(body.to_string())
                .unwrap(),
        )
    }

    #[tokio::test]
    async fn a_server_that_needs_a_newer_app_is_understood() {
        let e = check(answer(
            426,
            r#"{"error":"update_required","message":"this server needs notekpr 0.6.0 or newer: update this app","oldest_version":"0.6.0"}"#,
        ))
        .await
        .unwrap_err();
        assert!(e.is_update_required() && !e.is_offline());
        let m = e.message();
        assert!(
            m.starts_with("this server needs notekpr 0.6.0 or newer"),
            "{m}"
        );
        assert!(
            m.contains(notekpr_core::VERSION) && m.contains("local changes are kept"),
            "{m}"
        );
        let other = check(answer(403, r#"{"error":"forbidden","message":"no"}"#))
            .await
            .unwrap_err();
        assert!(!other.is_update_required());
    }

    /// A sign-in reaching a server that hands over to its next version
    /// (`503` with `Retry-After`) is sent again; read-only mode's `503`
    /// isn't over in a moment.
    #[tokio::test]
    async fn sign_ins_are_sent_again_while_the_server_hands_over() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let tries = std::sync::Arc::new(AtomicU32::new(0));
        let app = axum::Router::new()
            .route(
                "/api/v1/auth/dev-login",
                axum::routing::post({
                    let tries = tries.clone();
                    move || async move {
                        if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                            (
                                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                [("retry-after", "1")],
                                r#"{"error":"restarting","message":"try again"}"#,
                            )
                        } else {
                            (
                                axum::http::StatusCode::IM_A_TEAPOT,
                                [("x-took", "1")],
                                r#"{"error":"teapot","message":"handled"}"#,
                            )
                        }
                    }
                }),
            )
            .route(
                "/api/v1/oauth/device_authorization",
                axum::routing::post(|| async {
                    (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        r#"{"error":"read_only","message":"read-only"}"#,
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = Api::new(&server, Credentials::None).unwrap();

        let e = api.dev_login("alice").await.unwrap_err();
        assert_eq!(e.status(), Some(418), "{e}");
        assert_eq!(tries.load(Ordering::SeqCst), 2);
        let e = api.device_authorization("test").await.unwrap_err();
        assert!(e.is_read_only(), "{e}");
    }

    /// An address only just given is contacted there only: a redirect to
    /// another (here, a second listener) is never followed.
    #[tokio::test]
    async fn a_new_address_is_never_left_for_another() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let reached = std::sync::Arc::new(AtomicU32::new(0));
        let elsewhere = axum::Router::new().fallback({
            let reached = reached.clone();
            move || async move {
                reached.fetch_add(1, Ordering::SeqCst);
                r#"{"name":"notekpr"}"#
            }
        });
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}/api/v1/info", other.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(other, elsewhere).await.unwrap() });
        let app = axum::Router::new().route(
            "/api/v1/info",
            axum::routing::get(move || async move {
                (axum::http::StatusCode::FOUND, [("location", target)], "")
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let e = Api::without_redirects(&server, Credentials::None)
            .unwrap()
            .info()
            .await
            .unwrap_err();
        assert!(e.is_redirect(), "{e}");
        assert_eq!(reached.load(Ordering::SeqCst), 0);
        // What every other request does (a server once chosen): followed.
        let _ = Api::new(&server, Credentials::None).unwrap().info().await;
        assert_eq!(reached.load(Ordering::SeqCst), 1);
    }
}
