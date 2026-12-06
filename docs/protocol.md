# notekpr sync protocol and HTTP API (v1)

All endpoints live under `/api/v1`, except the operations endpoints at the
root (§10). Requests and responses are JSON unless noted. Binary values (keys,
ciphertexts) are **standard base64 with padding**. Timestamps are Unix
**milliseconds**. The authoritative type definitions are in
[`crates/core/src/protocol.rs`](../crates/core/src/protocol.rs), shared by the
server and every Rust client (CLI, agent gateway, browser, desktop app).

Authenticated calls send `Authorization: Bearer <token>`. Every app also
sends `Notekpr-App: <app>/<version>` with each request — `web/0.3.0`,
`cli/0.3.0`, `desktop/0.3.0`: which app it is and the release it was built as (`dev` for
builds not made for a release) — so the server can tell an app too old for
it to update (§11). The server accepts requests without it (older apps,
scripts). Errors return
`{"error": "<code>", "message": "..."}` (`/oauth/token` uses the OAuth shape
instead, §3) with codes `bad_request`, `unauthorized`, `forbidden`,
`not_found`, `conflict`, `stale_key` (412: content was encrypted with an
outdated key — the vault's or an individually shared note's; reload keys and
re-encrypt; pushes list it per update instead, §6), `too_large`,
`rate_limited` (429; with `Retry-After: <seconds>` when the request wasn't
handled at all, so the same request may be sent again then — the CLI waits
and retries up to 30 s; per client address and per person, §9),
`write_limit` (429 with `Retry-After`: the person — an agent's owner — has
sent as many changes as their daily write allowance lets them for now,
§9; nothing was done. Clients keep note edits and send them after
`Retry-After`, without retrying before; other writes fail until then),
`suspended` (429 with `Retry-After`: the account — an agent's owner's — is
suspended until then, §9, and every request with its sessions is refused;
clients keep note edits and try again after `Retry-After`),
`device_revoked` (404 from `GET /devices/{id}/envelope` and
`PUT /me/session/device`: the device was removed from the account or never
belonged to it — the only 404 after which a client may forget a device's
keys), `read_only` (503: the server refuses changes for now, §9 — clients
keep note edits and send them once it says it accepts changes again, §7;
other changes, such as creating a vault, fail and are tried again by the
person), `limit_reached` (403: an instance limit on accounts, vaults,
agents, quick notes or drawings, §9, §5.3, §5.5; the message says which), `vault_full`
(507: the vault reached its storage limit, §9 — clients keep note edits and
send them once `vault_full` says it has room, §7; files, revisions and
undoing a deletion fail until then),
`update_required` (426: the app is older than the server accepts, with
`oldest_version`, §11), `restarting` (503 with `Retry-After: 1`: the server
is handing over to its next version, or waiting to take over from the one it
replaces, and did nothing — send the same request again then; both apps do,
for up to 30 s; operations.md §7), `unavailable`, `internal`. Vaults the
caller is not a member of always return `404` so their existence cannot be
probed.

## 1. Data model the server sees

| Concept | Server knows | Server never knows |
|---|---|---|
| User | id, kind (human/agent), display name, e-mail (informational), OIDC `iss`+`sub` | passwords (none exist) |
| Account key | X25519 + Ed25519 public keys, self-signature | the account secret |
| Device | name, X25519 public key, status | device secret; account secret (only an HPKE ciphertext to the device) |
| Vault | id, owner, members + roles, key epoch, sequence head | name, description, icon and picture (encrypted `encrypted_meta`: `VaultMeta` JSON; the picture is a raster image of at most 128 px and 8 KiB, base64), vault keys (HPKE envelopes only) |
| Object | id (random; the index's is always `index`), vault, creator, created/updated time, size of ciphertexts, whether it is a drawing (§5.5) | its path, title or content |
| Update / snapshot | ciphertext, author (for updates also the author's device), sequence number, time | content |
| Attachment | id, size, uploader, upload time | name, type, path, content |
| Public link (§5.7) | its id and public key, which note it is for, who made it and when; each copy's size and time, its files' sizes and how many | the read key (the link's part after `#`), so the copy's name, icon, text and files |

Each vault has exactly one **index object** (`object_id = "index"`), a CRDT map
from entry id to `{path, kind, created, modified, trashed?, size?, mime?, icon?, order?}`
(`icon`: a note's or folder's emoji, a string of at most 16 characters
(longer ones are not shown), or a picture in its place: a map `{mime, data}`
with `mime` one of `image/webp`, `image/png`, `image/jpeg` and `data` the
image as a binary (a yrs buffer) of at most 4 KiB, which apps make a square
of at most 64 px; others are not shown. Being one value, an icon and a
picture replace each other and merge like any other value: setting either at
once on two devices leaves one. Apps from before pictures show none and
replace it as they do an icon. `order`: its place among the entries of its folder when put there
by hand, a string of base-62 digits `0-9A-Za-z` compared bytewise, not ending
in `0`, at most 32 long; others are ignored. Folders come first, then entries
with an `order` by it, then the rest A–Z; equal keys sort A–Z. Clients drop
it when an entry moves to another folder — `crates/core/src/order.rs`). Every
note is its own object holding a CRDT text with the Markdown source. Both are
[Yjs/yrs](https://github.com/y-crdt/y-crdt) documents; payloads are yrs **update
v1** encodings, encrypted.

The entries are the index document's root map `files`. Other root maps hold
other things and are left alone by apps that don't know them, which keep
them in the snapshots they make (a root map is only ever added, never
renamed or reused):

* `library` — in a person's quick notes (their Personal storage, §5.3)
  only: their saved shapes, as Excalidraw's library. Item id → the item as a JSON string, Excalidraw's
  `LibraryItem` without its id: `{status: "unpublished"|"published",
  created: ms, name?, elements: [Excalidraw elements]}`. Each item is one
  value: adding, replacing (same id) and removing items merge like the
  entries do — two devices adding items at once keep both —, but two
  changes of the same item at once keep one of them. Items hold elements
  only, no pictures (`image`, `embeddable` and `iframe` elements are
  refused, as in Excalidraw). An item is never split over updates, so apps
  refuse one whose JSON is larger than half of `max_update_bytes` (what one
  local change may carry) rather than queue an update the server would
  refuse. `.excalidrawlib` files are read and written by
  `crates/draw/src/file.rs`; the map's rules are `crates/core/src/library.rs`.

## 2. Encryption formats

Defined in `crates/core/src/crypto.rs` and `keys.rs`.

* **Symmetric envelope** (every update, snapshot, vault meta, attachment, key-chain link, prefs):
  `0x01 || epoch:u32be || nonce:24 || XChaCha20-Poly1305(ciphertext || tag)`.
  The key is `HKDF-SHA256(salt="notekpr/v1/hkdf", ikm=vault_key_epoch, info=purpose-label)`.
  AAD = `"notekpr/v1/aead" || purpose:u8 || header || len32(vault_id) || vault_id || len32(object_id) || object_id`.
  A ciphertext therefore cannot be moved to another vault, object, purpose or epoch.
* **HPKE sealed box** (vault key → member, account secret → device):
  `0x01 || enc:32 || ciphertext` using RFC 9180 base mode, DHKEM(X25519, HKDF-SHA256),
  HKDF-SHA256, ChaCha20-Poly1305, with domain-specific `info` and AAD binding the
  vault id, epoch and recipient user id (or user id and device id).
  **Version 2** (#77): `0x02 || enc:1665 || ciphertext`, the same with the
  hybrid KEM `MLKEM1024-P384` (HPKE KEM id `0x0051`, draft-ietf-hpke-pq;
  ML-KEM-1024 and P-384), sealed to a recipient's KEM key: the same `info`
  strings and AAD. HPKE binds the KEM's id into its key schedule, so a box
  can't be opened as the other version; the version byte isn't in the AAD.
  Openers choose the suite by the version byte; version 1 boxes keep opening.
* **Post-quantum account keys** (#77, #78): derived from the account
  secret's symmetric key `sym`, so nothing new is stored or handed between
  devices: the KEM key's seed is `BLAKE3-derive-key("notekpr v1 account kem
  seed MLKEM1024-P384", sym)`, the ML-DSA-87 (FIPS 204) key's
  `BLAKE3-derive-key("notekpr v1 account ml-dsa seed ML-DSA-87", sym)`. The
  KEM seed *is* the private key as draft-irtf-cfrg-concrete-hybrid-kems
  serializes it (public key: ML-KEM-1024's encapsulation key, then P-384's
  uncompressed point, 1,665 bytes); the ML-DSA seed is FIPS 204's
  `KeyGen_internal` seed (public key 2,592 bytes, signatures 4,627, hedged,
  empty context). A device's KEM key is a random seed of its own. Apps pin a
  person's keys by `BLAKE3-derive-key("notekpr v1 post-quantum keys pin",
  statement("notekpr/v1/pq-pin", suite:u16be, kem_public, "ML-DSA-87",
  ml_dsa_public))`.
* **Signatures**: Ed25519 (strict) over length-prefixed statements:
  account key self-signature `(user_id, key_version, enc_public, sign_public)`,
  device approval `(user_id, device_id, device_public)`,
  recovery update `(user_id, recovery_envelope)`, and since R3
  `recovery-update-v2` `(user_id, version:u64be, recovery_envelope)`.
  Since #77: `account-ml-dsa` `(user_id, "ML-DSA-87", ml_dsa_public)` and
  `account-kem` `(user_id, suite:u16be, kem_public)`, each signed by the
  account's Ed25519 key and by its ML-DSA key; `device-approval-v2`
  `(user_id, device_id, device_public, suite:u16be, device_kem_public)`.
  A device with a KEM key shows a verification code over `device-code-v3`
  `(user_id, device_id, device_public, suite:u16be, device_kem_public,
  account sign_public, account enc_public)` instead of `device-code-v2`.
* **Recovery key**: 256 random bits + 16-bit checksum, base32 in groups of five.
  Wraps the account secret (symmetric envelope, purpose `Recovery`, context = user id).
* **Key chain**: when a vault moves to epoch N, `link_N = Enc(key_N, key_{N-1})`.
  A member holding the newest key can recover all older ones.
* **Document keys** (every note's own key, §5.1): same envelope, but the
  epoch has its top bit set (`0x8000_0001`, `0x8000_0002`, …), so a ciphertext
  says whether it is under the vault key or the note's own key. A document key
  is wrapped for vault members under the current vault key (purpose `DocKey`,
  context `vault_id, object_id, epoch`) and for recipients with HPKE (scope
  `vault_id/object_id`). The note's title and icon for recipients are
  encrypted under it (purpose `ObjectMeta`: `{title, icon?, picture?}` JSON;
  `picture`: `{mime, data}` with `data` base64, as in the index). The vault index and attachments stay under the vault
  key.
* **Public links** (§5.7): a note's public copy and its files are under the
  link's own read key (purposes `PublicCopy`, `PublicFile`), the copy signed
  with the link's Ed25519 key; the link's secrets are sealed for whoever
  made it under their account key (purpose `PublicLink`).

## 3. Authentication

| Endpoint | Purpose |
|---|---|
| `GET /info` | server name, `version` (the release it was built as; `dev` for builds not made for a release), `dev_mode`, `oidc_enabled`, `oidc_display_name` (the login button's label; null without OIDC), size limits (`max_attachment_bytes`, `max_update_bytes`, `max_snapshot_bytes`; older servers omit the last: it is `max(16 × max_update_bytes, 32 MiB)`), `note_keys` (notes can have their own keys, §5.1), `read_only` (`manual` while the server refuses changes, §9; absent otherwise; older servers also said `storage_full`), `purge_undo_days` (how long deleting something for good can be undone, §6; 0 or absent: not at all), `app_sign_in` (apps can sign in through the system browser, below: false without OIDC; absent on older servers), `account_page` (`{url, label}`: where people manage their account elsewhere, §9 — what the link says, by default `Account at <host>`; absent when the server has none), `public_notes` (notes can be made public now, §5.7; absent on older servers), `feedback_url` (where the apps' *Feedback* link goes, `NOTEKPR_FEEDBACK_URL`; absent when the operator turned it off, and on older servers), `kem_suites` (the KEMs the server takes post-quantum keys for, §4.1: `["MLKEM1024-P384"]`; absent on older servers) (no auth) |
| `GET /auth/oidc/start?return_to=/path` | 303 to the identity provider (authorization code + PKCE + nonce); sets an HttpOnly, SameSite=Lax `notekpr_login` cookie that binds the login to this browser. An app's sign-in adds `redirect_uri`, `code_challenge` and `code_challenge_method` (below) |
| `GET /auth/oidc/callback` | provider redirect target; requires the `notekpr_login` cookie of the browser that started the login (otherwise `#error=login_failed`, which closes login CSRF); redirects to `/auth/complete#code=…&return_to=…`, or for an app's sign-in to the page confirming it (below) |
| `GET /auth/oidc/app`, `POST /auth/oidc/app {approve}` | an app's sign-in, confirmed by the person comparing a code (below) |
| `POST /auth/exchange {code, code_verifier?}` | one-time code (120 s) → `SessionResponse {token, expires_at, user}`; a code given out for an app needs `code_verifier` (below) |
| `POST /auth/dev-login {username, display_name?}` | **development mode only** (`--dev-mode`), otherwise 404. The account's e-mail address is `<username>@example.com`: what invites it (§5.6) |
| `POST /auth/logout` | revoke the current session |
| `GET /me/sessions`, `DELETE /me/sessions/{id}` | list / revoke own sessions |

Identities are keyed by `(iss, sub)`; the e-mail claim is never used for
identity. Successful login creates the user but grants access to nothing.
A first login is refused while the server is read-only or at its accounts
limit (§9): `dev-login` answers `read_only` / `limit_reached`, the OIDC
callback redirects with `#error=no_new_accounts`. People who have an account
still sign in.

**Apps signing in through the system browser** (the desktop app,
[desktop.md](desktop.md)) come back to themselves over loopback (RFC 8252),
with the one-time code bound to the app that asked by PKCE (RFC 7636):

1. The app listens on `http://127.0.0.1:<port>/<path>` (or `http://[::1]:…`)
   and opens `GET /auth/oidc/start?redirect_uri=<that address>&code_challenge=<base64url(SHA-256(verifier))>&code_challenge_method=S256`
   in the default browser. `redirect_uri` must be an IP-literal loopback
   address, `http`, with a port and a plain path (`[A-Za-z0-9/_-]`, at most
   128 characters) and nothing else — no name (`localhost`), query, fragment
   or user. The two go together, S256 only; otherwise `400`. The login
   cookie is set as for the web app.
2. After the identity provider, the callback keeps the sign-in waiting (10
   minutes, table `app_sign_ins`) and sends the browser to `GET
   /auth/oidc/app` with an HttpOnly, SameSite=Lax `notekpr_app` cookie
   naming it. That page, the server's own (no script, nothing on it from
   anyone else), shows the code the app shows meanwhile — both derive it
   from the challenge, `keys::app_sign_in_code`: 40 bits, `ABCD-EFGH` — and
   asks the person to continue only if they match: a sign-in link someone
   else made carries their challenge, so their code. Its form posts to
   `POST /auth/oidc/app` (`approve=yes|no`, and `form`: a token derived from
   the cookie, which only a page that could read the form has — the cookie
   reaches sibling sites' forms too); a post without the cookie or the
   token, or with an `Origin` other than the server's, uses nothing up and
   gets `400`. The page has headers of its own: `Referrer-Policy:
   same-origin`, so its post carries the server's `Origin` (browsers send
   `null` under the server's usual `no-referrer`), and a CSP whose
   `form-action` also allows the app's address, which covers where the
   form's answer sends the browser: `http://127.0.0.1:<port>`, or for
   `[::1]`, which CSP can't name, `http://*:<port>`. Continue sends the browser to `<redirect_uri>?code=…` (a
   query: no fragment reaches the app's listener), Cancel to
   `<redirect_uri>?error=access_denied`; either uses the sign-in up, and
   without its cookie, used up or expired the page says the sign-in is over
   (`400`). Errors before that (`?error=…`, the web app's codes) go to the
   app only for the browser that started the sign-in (its login cookie);
   another browser lands on the server's own `/auth/complete#error=…`. The
   sign-in's state is used up either way.
3. The app swaps the code with `POST /auth/exchange {code, code_verifier}`.
   A code given out for an app is swapped only with the verifier (43–128
   characters, RFC 7636 §4.1) whose S256 is its challenge — otherwise `401`
   like an unknown code, and the code is used up. The session is labelled
   `desktop` (the web app's `browser`).

**The desktop app's page** comes with the app, not from the server: its
origin is `tauri://localhost` (Linux, macOS) or `http(s)://tauri.localhost`
(Windows), and it calls `/api/v1` from there. The server answers CORS for
exactly these origins — methods `GET`, `POST`, `PUT`, `PATCH`, `DELETE`;
headers `Authorization`, `Content-Type`, `Notekpr-App`; exposes
`Retry-After`; `Vary: Origin`; no credentials (the API takes bearer tokens,
never cookies) — and for no other: web pages can't call the API from
another origin. Its `Notekpr-App` is `desktop/<version>`.

**The desktop app's own server** (*Only on this computer*,
[desktop.md](desktop.md#only-on-this-computer)) is this server, run by the
app inside itself, for one account. Clients use it unchanged; what
differs:

* It listens on `127.0.0.1` only, on a port chosen at each start, and
  answers any request (the API, the WebSocket's upgrade, `/healthz`,
  `/readyz`) whose `Host` isn't exactly `127.0.0.1:<port>` with `421`, and
  one with an `Origin` other than the app's own (a web page's) with `403`.
* No sign-in: `/auth/oidc/*`, `/auth/exchange`, `/auth/dev-login` and
  `/oauth/*` answer `404`, as for unknown paths, and `GET /info` says
  `app_sign_in: false`. The app makes the account's sessions in its own
  process, labelled `this computer`, and gives one to its window; they
  last and end as any session.
* No agents (`/agents*`), administration (`/admin/*`) or `/metrics`: `404`.
  No web files.
* It is admin-less, with no admin clients; its instance settings are the
  defaults, but for the rate limit, which the app raises (one person's
  window and Markdown folder, from one address).
* Nothing in the API says a server is one: the window learns it from the
  app.

**Native clients** use the RFC 8628 device authorization grant:

1. `POST /oauth/device_authorization` (form: `client_id`, `client_name`) →
   `{device_code, user_code, verification_uri, verification_uri_complete, expires_in, interval}`.
2. The user opens `verification_uri_complete` in the web app (signed in via OIDC);
   the web app calls `GET /oauth/device?user_code=` →
   `{user_code, client_name, created_at, expires_at, requested_from?}` and
   `POST /oauth/device/decision {user_code, approve}`. `requested_from` is
   the address step 1 came from (with `--trust-proxy`, the one the proxy
   reports), shown so a code someone else asked for — sent to the user to
   phish an approval — stands out. The server keeps it only with the pending
   code and never logs it ([security](security.md)).
3. The client polls `POST /oauth/token` (form: `grant_type=urn:ietf:params:oauth:grant-type:device_code`,
   `device_code`) and gets `authorization_pending`, `slow_down`, `access_denied`,
   `expired_token`, `invalid_grant` (unknown or used code), `invalid_request`
   (no `device_code`) or a `TokenResponse`.

**Agents** use the client credentials grant: `POST /oauth/token`
`grant_type=client_credentials` with HTTP Basic (`client_id:client_secret`) or
form fields. Tokens are short-lived (default 1 h). Missing or wrong
credentials (or a revoked secret, a disabled agent or owner) get `401
invalid_client`. Tokens count against the owner's limits (§9): none while
the owner is suspended (`429 suspended`), at most `auth_rate_limit_per_min`
a minute per owner from every address (`429 rate_limited`; both with
`Retry-After`), and an agent keeps at most 20 that work — getting another
ends the oldest.

Errors from `/oauth/token` are RFC 6749 `{error, error_description?}` (`400`
unless noted), not the `{error, message}` shape above; an unknown
`grant_type` gets `unsupported_grant_type`.

## 4. Account keys, devices, recovery

| Endpoint | Notes |
|---|---|
| `GET /me` | `MeResponse {user, account_key?, has_recovery, session}` |
| `DELETE /me` | people (agents `403`): delete one's account for good, at once — refused (`409`) while one is the last owner of a vault other people are in (one's own agents aside): someone else is made an owner of it first, or it is deleted. The vaults only one owns go, with everything in them (members — one's agents — get `deleted`); one leaves those one owns with others, which stay theirs; then one's quick notes, agents, devices, sessions, keys, sign-in identities and preferences; one leaves the other vaults (`members_changed`) and notes shared with one (`shares_changed`), whose owners' apps renew the keys one held (§5.4). Signing in again makes a new account. `204` |
| `PUT /me/account-key` | one-time `AccountSetupRequest`. Humans must include `recovery_envelope` and `device` (first device with its account envelope and an approval signature). Agents send only `key`. Optional `pq_keys`: the account's post-quantum keys from the start (§4.1); a first device with a `kem_public` is approved with it (§4.1), and with `pq_keys` its approval may carry a second half (`device.pq_signature`, §4.1), checked with them (`400` without `pq_keys` or if it doesn't verify) |
| `PUT /me/pq-keys` `AccountPqKeys` | people and agents: publish the account's post-quantum keys (§4.1), once; the same keys again are taken (`204`), others refused (`409`); signatures that don't verify with the stored account key `400` |
| `GET /me/recovery` | the recovery envelope (encrypted under the recovery key) |
| `PUT /me/recovery {recovery_envelope, signature, version?, pq_signature?}` | rotate the recovery key; signature by the account key. With a `version` (clients use the time in ms) the signature covers it and the server accepts only a higher one than the last (`409` otherwise); once one is stored, unversioned updates are refused too, so older updates can't be replayed. `pq_signature`: its second half (§4.1), which apps send once the server has the account's post-quantum keys; checked with them (`400` without published keys, `403` if it doesn't verify) |
| `GET/PUT /me/prefs` | encrypted per-user data with `expected_version` optimistic concurrency. Inside the encryption the web client keeps a `counter` that goes up with every save, and its own sealed copy: an older copy from the server is not used. Whatever copy is used, clients keep the `pins`, `share_roots` and `log_heads` they have (none is dropped or changed by another copy; heads never go back), and save it again if it lacked some; the CLI keeps what it has seen of them, and the counter, in its profile, so it never saves a copy without them or counted lower |
| `GET /me/export` | `EncryptedExport`: everything the caller can read, as stored — vaults (keys, the whole log, attachments, `owner_id`, `member_log`: the vault's membership log) and individually shared notes (with their vault's `owner_id`, and their keys' `signer_proof` as `GET …/keys` gives it), plus the recovery envelope, `prefs` (the caller's encrypted preferences: whom their apps trust, for a recovery to check the logs against; absent from older servers, like `member_log`) and `users` (`{id, display_name}` of the members of the caller's vaults and of the authors of what it holds; for notes shared with the caller only their owner and authors, never their vault's other members), so a recovery can name comments' authors. For offline decryption with `notekpr recover`; nothing else in it is readable without the caller's keys. `notekpr-server export-user` writes the same from a database or backup file. `format` is 1, 2 once it holds a key sealed to a KEM key (a version 2 box, §2), or 3 once a membership log in it (or an owner proof) has post-quantum keys or signatures (§5.2): an older `notekpr recover` then says it's too old (servers before 1.2.0 say 1 whatever it holds, before 1.3.0 at most 2). |
| `GET /me/audit` | the newest 200 audit entries about the caller (devices, keys, agents, sessions); those of an account's setup, a device's approval or upgrade and a recovery update say whether its signature had a second half (`details.hybrid`, §4.1) |
| `PUT /me/session/device {device_id}` | label the current session with its device |
| `GET /devices` | own non-revoked devices |
| `POST /devices {device_id, name, enc_public, kem_public?}` | register a **pending** device, with its KEM key if it has one (§4.1); other connections get `user_event: device_pending`. `409` before the account has keys, or while 10 devices are pending |
| `GET /devices/{id}/envelope` | account secret encrypted to that device (only when active; `409` while pending) |
| `POST /devices/{id}/activate {account_envelope, signature, pq_signature?}` | approve; `signature` = account signature over the device approval statement (`device-approval-v2` for a device with a KEM key, whose `account_envelope` must then be a version 2 box sealed to it: `403`, `400` otherwise), `pq_signature` its second half as for `PUT /me/recovery`. Used by an existing device, or by the new device itself after recovery. |
| `PUT /devices/{id}/kem {kem_public, approval_signature, account_envelope, pq_signature?}` | the device's own upgrade (§4.1), from a session bound to it only (`404` otherwise): its KEM key, `device-approval-v2` covering it (`pq_signature`: its second half, as for `PUT /me/recovery`), and the account secret sealed to it (a version 2 box), stored together, replacing the box sealed with X25519 alone. The same key again is taken (a retry), another refused (`409`); a device no longer active `404` (`device_revoked`) |
| `PATCH /devices/{id} {name}`, `DELETE /devices/{id}` | rename / remove (revokes the device's sessions) |

Device approval UX: both devices display
`device_verification_code(user_id, device_id, device_public, account_public)`
(12 base32 characters, statement `device-code-v2`, or `device-code-v3` for a
device with a KEM key, which it covers too); the user approves only if
they match. The approving device uses its own account key; the new device uses
the published account key (`GET /me`, self-signature checked) and pins it. An
envelope that unwraps to a secret of any other account key is refused, so a
server can't hand a new device a secret of its own: anyone can encrypt to a
device's public key, but the code would differ.

### 4.1 Post-quantum keys

Keys handed to people and devices are sealed with X25519 (version 1 boxes,
§2) or, since #77, with the hybrid KEM `MLKEM1024-P384` (version 2), which
holds as long as ML-KEM-1024 or P-384 does. The X25519 keys stay: they're
what the fingerprint and the membership log pin, and old boxes keep
opening.

* **An account's** KEM key and ML-DSA-87 key (#78) are derived from its
  secret (§2), so every device that holds it has them. They're published
  once, as `AccountPqKeys {user_id, kem_suite, kem_public, ml_dsa_public,
  ml_dsa_by_ed25519, ml_dsa_by_ml_dsa, kem_by_ed25519, kem_by_ml_dsa}`: the
  Ed25519 key introduces both, the ML-DSA key signs itself and the KEM key.
  The server checks every signature against the stored account key. They're
  served apart from `PublicAccountKey` (~13 KB a person): `GET
  /users/{id}/pq-keys`, wherever `GET /users/{id}` answers, and to a
  vault's owners for someone whose acceptance of an invitation to it waits
  for their apps (`null` while the person has none; `404` for anyone
  else); a
  vault's members' in one answer (`GET /vaults/{v}/pq-keys`, members only).
* **A device** makes its own KEM key from a random seed: from the start
  (`kem_public` when it registers; approved with `device-approval-v2`, its
  verification code `device-code-v3`), or later by upgrading itself
  (`PUT /devices/{id}/kem`). Its account secret is then sealed to it.
* **When:** apps learn from `GET /info` whether the server lists the
  suite as they start, and again once their live connection reopens (the
  server may have been updated meanwhile); then they upgrade the account,
  the device, and their own boxes of what they have open. What was
  refused (a read-only server, say) is tried again then, or as the server
  accepts changes again. Every step can be repeated.
* **One's own boxes** of vault keys and of notes shared with one are sealed
  again to one's KEM key with `PUT /vaults/{v}/keys/own` and
  `PUT /vaults/{v}/objects/{o}/keys/own` (`OwnKeysRequest {envelopes: [{epoch,
  envelope}]}`): version 2 boxes only, each replacing a box the caller has at
  that epoch (`409` for one they don't: nothing is added), all or none;
  nobody else's. A note's owners' grant signatures stay: they sign the key,
  not the box.
* **Clients** (`notekpr_sync::pq`) seal a key to someone's KEM key only
  if its signatures verify with their pinned account key
  (`AccountPqKeys::verify`), and pin the keys' hash (`AccountPq::pin`) in
  the synced settings' `pq_pins` (user id → hash), kept like `pins`: never
  dropped or changed by another copy. Other keys later, or none for someone
  pinned with some, are refused like a changed account key: nothing is
  sealed to them, not even with X25519 (`EngineError::KemKeyMissing`; a
  rotation leaves them out, `without`). Everyone else gets a version 1 box,
  as before. Once one of a person's apps saw their server list the suite
  (`GET /info`), it's remembered (`kem_seen` in the synced settings, never
  unset): a server that stops listing it is refused, and a new device
  without a KEM key is neither approved nor unlocked with the recovery key.
  An app pins someone's post-quantum keys only with an account key it
  checked against its own pin (an invitee's once their acceptance checked
  out). The desktop app's window upgrades the device it shares with its
  Markdown folder and hands it the KEM seed; the folder never makes one.
* **Older apps** can't open version 2 boxes: servers from the release
  that brought them (1.2.0) need apps from it on (§11). During an update
  the previous server, still answering for a few seconds, accepts them,
  so an older app may get a box it can't open before it's told to
  update.
* **Sizes:** a box sealed to a person or device may be up to 4 KiB in
  version 2 (~1.7 KB for a key, ~1.8 KB for an account secret), 1 KiB in
  version 1. Requests carrying a vault key's rotation (`POST …/keys/rotate`,
  `DELETE …/members/{u}`) may be up to 8 MiB, other requests 1 MiB.
* **Hybrid signatures (#79).** Wherever a signature decides who gets a
  key, a second field may carry an ML-DSA-87 signature by the account's
  ML-DSA key over the same statement (`pq_signature`, 4,627 bytes; hedged,
  empty context): the membership log (§5.2), note-key grants (§5.1),
  invitations and their acceptances (§5.6), device approvals and recovery
  updates (§4). One rule: if the verifier
  knows the signer's ML-DSA key, the signature counts only with both
  halves; if it doesn't, Ed25519 alone, as before. What changes from place
  to place is how the verifier knows the key: the vault's membership log
  for its members (§5.2), an owner proof for people a single note is
  shared with, the account's stored keys at the server (device approvals
  and recovery updates, which only the server checks: there a missing
  second half is still taken, until #84). Ed25519 signatures stay 64
  bytes everywhere. `GET /info`
  lists `hybrid_signatures: ["ML-DSA-87"]`; apps sign with both halves,
  and put post-quantum keys into a log, only once their server lists it,
  and remember having seen it (`hybrid_seen` in the synced settings, never
  unset): a server that stops listing it is refused, since an older one
  would store entries without their second half and the log would never
  verify again. Not covered: what's signed to say who wrote something
  (updates, snapshots, comments, public links), which stays Ed25519. Older
  apps can't verify such logs, and would go on signing an older vault's
  with Ed25519 alone: servers from the release that brought them (1.3.0)
  need apps from it on (§11).
* **What's replaced is gone** from the live database: it overwrites what's
  deleted (`secure_delete`), and the write-ahead log is checkpointed a
  second after a box is replaced or a device removed, and every five
  minutes, so a later copy of `notekpr.db` and its log doesn't hold the
  boxes sealed with X25519 alone. Copies made before keep them: backups,
  exports, and the copy the server makes before migrating a database
  (docs/operations.md §6, §7). The checkpoint waits for no reader: one on an
  older snapshot holds it back (it tries again), never the writes.

## 5. Vaults, members, keys

Roles: `owner` (members, keys, settings, deleting the vault; a vault starts
with one, its creator, and may have several, all equal — any may demote or
remove another — and always keeps one),
`admin` (an editor who also runs the vault's tasks: emptying the trash —
deleting notes and attachments for good — and the activity log; people
only, never agents), `editor` (writes, moves things to the trash) and
`viewer` (reads; comments unless the owner turns it off, §6.1). Single notes
are shared as `editor` or `viewer`. "editor/owner" below includes admins.
The whole picture, for people: [roles.md](roles.md).
Apps keep roles from newer releases they don't know (§11); the server
refuses roles it doesn't know (`400`).

| Endpoint | Role |
|---|---|
| `GET /vaults` | caller's vaults with role, `encrypted_meta`, `key_epoch`, `head_seq`, `viewers_comment` (§6.1), `kind` (`regular` or `quick_notes`, §5.3; absent on older servers; apps don't show a vault of a kind they don't know, §11), `note_limit` (quick notes: how many notes they may hold; `"unlimited"` for every other vault), `drawing_limit` (how many drawings it may hold: its own `drawing_allowance`, else `drawings_per_vault`, §5.5; `"unlimited"` by default and from older servers), `storage_bytes` (what its encrypted content takes, §9) and `storage_limit_mb` (its storage limit: its own, else `storage_per_vault_mb`; for quick notes the owner's `quick_notes_storage_allowance`, else `quick_notes_storage_mb`; `"unlimited"` by default). `GET /vaults/{v}` answers the same for one vault (the apps show its id and size in its settings: people ask an administrator for more room by the id). For the owner also the keys to renew (§5.4): `rotation_pending` (the vault key) and `notes_rotation_pending` (note ids); absent when there are none |
| `POST /vaults {id, encrypted_meta, key_envelope, log_entry?, signed_from_start?, kind?}` | human; the client picks the id and wraps epoch 1 to itself; `log_entry` starts the membership log (§5.2), and `signed_from_start`, the entry after it, can only be `require_signed` from 0 (`400` otherwise): stored with the vault, so every change to it is signed from its start; `kind: "quick_notes"` makes the caller's quick notes (§5.3; `409` if they have them); a kind the server doesn't know is refused (`400`) |
| `GET/PATCH/DELETE /vaults/{v}` | read: member; update (`encrypted_meta`, `archived`, `viewers_comment`): owner (never quick notes: `400`); delete: owner |
| `GET /vaults/{v}/keys` | member: own envelopes for every epoch granted + full key chain; the notes' document keys (`objects`, `object_chain`), which notes are shared individually (`shared`; absent on servers from before notes had their own keys) and for those where sharing started (`share_from`: note → first shared epoch) |
| `GET /vaults/{v}/members` | member: `MemberInfo {user (with account key), role, has_current_key}` |
| `GET /vaults/{v}/pq-keys` | member (never someone a single note is shared with): the post-quantum keys (`AccountPqKeys`, §4.1) of the members who have them |
| `PUT /vaults/{v}/keys/own` `OwnKeysRequest` | member: one's own boxes of the vault's keys sealed again to one's KEM key (§4.1) |
| `POST /vaults/{v}/members {user_id, role, key_envelope?, log_entry?, invitation_id?}` | owner; never in quick notes (`400`, §5.3). A person joins only by an invitation they accepted (§5.6): `invitation_id` names it, for this vault, this person and this role (`400` without one, `409` if it isn't accepted or is for someone else), and it ends in the same transaction; one's own agents join without. Without an envelope the member is "pending keys" until an owner's client grants them. Role `owner` is refused (`400`: owners are made from members, below), and `admin` for an agent (`400`); an agent can be added only by its owner (`404` otherwise). Membership supersedes single-note shares: adding someone removes their shares of notes in that vault and those notes' keys |
| `PATCH /vaults/{v}/members/{u} {role, log_entry?}` | owner; to `owner` with a `make_owner` entry (§5.2), so only in a vault with a log (`409` without an entry): people with account keys only (agents `400`, no keys yet `409`, an owner already `409`). An owner's role changes too, also one's own, while another owner stays (`400` otherwise); never `admin` for an agent (`400`) |
| `DELETE /vaults/{v}/members/{u}` `RemoveMemberRequest {log_entry?, rotation?}` | an owner removes anyone, other owners too while one stays (`400` otherwise), with `rotation`: the vault's new key for everyone else (`RotateKeysRequest`, checked as `keys/rotate` once the person is gone), stored in the same transaction — without it `400`, and nothing changes if it is refused. The person removed gets `access_revoked`, never the new key's `key_rotated`. Anyone can remove themselves, an owner while another stays (no `rotation`, `400` otherwise; the body is optional); if they had the vault key it is to be renewed (§5.4). When the member whose vault it is (`owner_id`) stops being an owner, it becomes the other owner's who has been a member longest |
| `GET /vaults/{v}/log?since=` | member: the membership log, `MemberLogResponse {entries}` (§5.2) |
| `POST /vaults/{v}/log {entry}` | owner: a `checkpoint` (vaults without a log), a `rekey`, a `share` of a note already shared, `require_signed`, a `pq_keys`, or a `remove` of someone who already left (§5.2) |
| `POST /vaults/{v}/keys/grant {envelopes}` | owner fills missing envelopes for the current epoch |
| `POST /vaults/{v}/keys/rotate {new_epoch, chain_link, encrypted_meta, envelopes, objects, log_entry?, without?}` | owner; `new_epoch = current + 1`; envelopes must cover exactly the members that have account keys, except those listed in `without` — left out on purpose because their account key changed and the owner hasn't verified it (they stay members without the current key and get it later through `keys/grant`); `objects` (`ObjectKeyChange {object_id, update}`) moves **every** note with a document key to its next epoch in the same transaction (each a rotation as in §5.1, wrapped under the new vault key), else `409` |
| `GET /vaults/{v}/audit` | owner and admins: the newest 500 membership, key and deletion events (no content) |
| `GET /users/search?q=` | whom the apps suggest when sharing: people the caller already shares a vault or a note with whose display name starts with `q` or whose e-mail is `q` (with the instance setting `user_directory: "search"`: anyone's), plus the caller's own agents; at least 2 characters (shorter: no results), at most 10 results. Anyone else is invited by address (§5.6) |
| `GET /users/{id}` | public profile + account key of a user the caller may interact with (themselves, people they share a vault or a note with, their agents; with `user_directory: "search"`, anyone); without the e-mail for people connected only through an individually shared note |

Clients **must** call `PublicAccountKey::verify()` before wrapping a key to a
fetched public key, and should pin fingerprints (trust on first use) and show
them for out-of-band comparison.

### 5.1 Note keys and sharing single notes

Every note has its own *document key*. A client creating a note registers a
key for it (**private**: wrapped only under the vault key) *before* uploading
any of the note's content, so none of it is ever under the vault key. Notes
from before this (under the vault key) move to their own key lazily, at their
next snapshot. The index and attachments stay under the vault key.

A vault owner can share one note with people who are **not** members of the
vault. Sharing starts with a **fresh** document key that has no chain link to
the note's earlier keys; the server remembers that epoch (`share_from`) and
hands recipients only content from it on. Recipients receive only that key and
can reach only that note — never the vault index, other notes, attachments,
member list, vault key, or the note's history from before it was shared.

| Endpoint | Role |
|---|---|
| `PUT /vaults/{v}/objects/{o}/key` `ObjectKeyUpdate {epoch, vault_envelope, chain_link?, envelopes, encrypted_meta, snapshot?, private?, without?, kind?}` | See the three kinds below. `vault_envelope` must be wrapped under the vault's *current* epoch (else `412 stale_key`). A `snapshot` must be under the new key and its `covers_seq` must cover every stored update of the note (else `412 stale_key`). When the key is the first thing stored of an object, `kind` says what it is (`note`, the default, or `drawing`, §5.5); it is ignored otherwise. |
| `GET /vaults/{v}/objects/{o}/keys` | member or recipient: `ObjectKeysResponse {object_id, role, current_epoch, envelopes (own), chain, encrypted_meta, member_envelopes?, shared?, signer_proof?}`. Recipients: the chain only from `share_from` on; their envelopes carry the owner's grant `signature` (below), and `signer_proof` the membership log entries showing that whoever signed their newest one (`signed_by`) is an owner: from the log's first entry, the entries that made each one on the way an owner and pinned their key (§5.2). Members: the note's key at every epoch wrapped under the vault key (`member_envelopes`), every chain link, and whether it is `shared` — so after a note's `key_rotated` / `shared` event they reload that note's keys alone, not the vault's |
| `PUT /vaults/{v}/objects/{o}/keys/own` `OwnKeysRequest` | someone the note is shared with (`404` for anyone else, members too): their own boxes of its keys sealed again to their KEM key (§4.1), the grant signatures kept |
| `PUT /vaults/{v}/objects/{o}/keys/signatures {grants: [{user_id, epoch, signature, pq_signature?}]}` | owner: grant signatures for keys given before grants were signed, signed by someone no longer an owner, or without their second half (#79); a grant signed again without one loses the one it had; a signature of the wrong size `400` |
| `PUT /vaults/{v}/objects/{o}/meta {encrypted_meta}` | writer: the title recipients see, under the current document key (else `412 stale_key`) |
| `GET /vaults/{v}/objects/{o}/shares` | member: `ObjectShareInfo {user, role, added_at, added_by, has_current_key, key_signed, signed_by?, key_pq_signed}` (`signed_by`: who signed their current key's grant; `key_pq_signed`: with both halves, #79; older servers leave both out) |
| `POST /vaults/{v}/objects/{o}/shares {user_id, role, envelope, log_entry?, invitation_id?}` | owner; never in quick notes (`400`, §5.3); `role` is `editor` or `viewer`; the envelope wraps the current document key to the person (else `412 stale_key`). Someone new gets it only by an invitation to this note they accepted (§5.6, as for members; one's own agents without). Vault members are refused (`409`), and so is a note whose sharing has not started (`409`: give it a fresh key first). Someone it is shared with already is refused too (`409`), unless they lack the current key (left out of a rotation, `without`): then they get it, with this role (no invitation). |
| `PATCH /vaults/{v}/objects/{o}/shares/{u} {role, log_entry?}` | owner |
| `DELETE …/shares/{u}` `RemoveShareRequest {log_entry?, rotation?}` | owner, with `rotation`: the note's new key for the people it stays shared with (an `ObjectKeyUpdate` rotation, below), stored in the same transaction — without it `400`, and nothing changes if it is refused. The person removed gets `access_revoked`, never the note's `key_rotated`. Recipients may remove the note from their list (no `rotation`, `400` otherwise; the body is optional); its key is then to be renewed (§5.4) |
| `GET /shares` | notes shared with the caller: `SharedNote {vault_id, object_id, role, owner, shared_by, key_epoch, encrypted_meta, added_at}` |
| `GET /vaults/{v}/objects/{o}/changes?since=` | that note's part of the log, with its comments (§6.1) (same shape as `/changes`) |

The kinds of `PUT …/key`:

| Kind | Request | Who |
|---|---|---|
| **Private first key** | `private: true`, `epoch = 0x8000_0001`, no chain link, no envelopes; a covering `snapshot` only if the note has content already (lazy move of an older note) | any writer, agents included |
| **Sharing starts** | `private: false` and either the first key (`0x8000_0001`) or `current + 1` **without** a chain link; a covering `snapshot` is required; no envelopes (people are added afterwards); refused (`409`) while the note has recipients | owner |
| **Rotation** | `epoch = current + 1` with a `chain_link`, and `envelopes` for exactly the current recipients (else `409`), apart from those listed in `without` (their key changed; sharing the note with them again gives them the key) | owner |

**Grant signatures.** Every note key an owner gives someone it is shared
with (`envelopes` of a share, a rotation or a vault rotation) carries
`signature`: Ed25519 by that owner over `statement("notekpr/v1/sig/note-key",
[vault_id, object_id, user_id, epoch:u32be, commitment])`, the commitment
being BLAKE3 (context `notekpr v1 note key commitment`) over
`statement("note-key", [vault_id, object_id, epoch:u32be, key])`. Recipients
use only their newest envelope, and only if the signature verifies with the
key that `signer_proof` shows for the owner who signed it — `signed_by` on
the envelope; older keys follow from the chain. So a server can't hand them
a key of its own. Owners' clients sign again, when they open the vault, the
grants of keys given before this (`key_signed` says which) and those signed
by someone their log no longer has as an owner (`signed_by`).

Grants are hybrid signatures (§4.1, #79): once the server takes them,
owners' clients sign both halves (`pq_signature`, ML-DSA-87 over the same
statement), and recipients require both where `signer_proof` gives the
signer's post-quantum keys (in a vault made from 1.3.0 on, always). An
owner's client signs again, with both halves, every grant of the vault's
shared notes that lacks the second (`key_pq_signed`) before it writes an
owner's keys into the log (§5.2), its own included, so nobody's key stops
counting; and again whenever it signs missing grants.

A repeated private first key for a note that has one is refused (`409`;
clients reload keys and see it registered). Recipients use
`GET /vaults/{v}/objects/{o}[/snapshots[/{id}]]`, `/changes` and
`POST /vaults/{v}/updates` / snapshots for that note only. Reads by recipients
return **only payloads under a document epoch at or after `share_from`**.

**Positions.** Recipients never see the vault's sequence numbers, which
would tell them how much happens in the rest of the vault. The server
numbers each note's updates and its comments' (`c_<note>`) together, one by
one, and tells recipients **positions in the note counted from where sharing
last started**: everything they get that holds a sequence number holds a
position instead — an update's `seq`, `head_seq` and `next_since` of
`/changes` and of `synced`, `since` (theirs), a snapshot's `covers_seq` (how
far in the note it covers: `0` for the snapshot sharing started with), push
results and `ack`s, `snapshot_created`. They don't get `purged` or
`restored` (the note deleted for good is shared with nobody: they get
`access_revoked`), nor the signatures of snapshots (they sign the vault's
number, which could be found by trying them all). Sharing that starts afresh
(a new key without a chain link, once the note is shared with nobody) counts
from `0` again: an app that kept a position for the note from before starts
over (it sees the key change, or a `head_seq` below its position). A
snapshot a recipient stores names `covers_seq: 0` (signed so; anything else
is `400`): it covers none of the vault's log, as they can't name it — so it
never stands in for updates in a catch-up, and everyone receives it, as a
revision or carrying an update too large to push (§6). Members see all of
this in sequence numbers, as always. (Older servers told recipients the
vault's numbers: apps start each note shared with them afresh once.)

Once a note has a document key, the server accepts its updates and snapshots
only under the **current** document epoch; anything else (an older client
still using the vault key, or a key that was just rotated) is refused as
`stale_key` — in a push, that update alone is listed in `rejected` (§6); a
snapshot gets `412`. Clients reload keys and re-send. Rotating the vault key
renews every note's key in the same request (removed members knew them).

### 5.2 The membership log

Every vault has a **membership log** (`crates/core/src/memberlog.rs`): a
hash chain of entries, each signed by someone who is an owner at that point
(a `leave` is signed by the member who leaves). Clients verify it from its
first entry, against the key of whoever signed that — the vault's creator:
their own, or the one they pinned for that person (the entry names them and
the key it pins, `memberlog::creator`), also once the creator has gone — so
the server can neither add members nor hand out vault keys no owner made.

`LogEntry {seq, prev, signer, signed_at, body, signature, pq_signature?}`;
`seq` counts from 0, `prev` is the previous entry's hash (32 zero bytes for
the first). Bodies (`kind`):

| `kind` | Fields | Means |
|---|---|---|
| `create` | `owner` (member), `key_commit` | first entry of a new vault; commits to epoch 1's key |
| `checkpoint` | `members`, `epoch`, `key_commit` | first entry of a vault from before the log: its members as the owner's client saw them, trusted from here on |
| `add` | `member` | someone joins (keys pinned; empty keys: "pending keys") |
| `role` | `user_id`, `role` | a role changes (never to owner; from owner while another stays) |
| `make_owner` | `user_id` | a member with account keys becomes an owner, equal to the others |
| `rekey` | `member` | an owner pins a member's (new) account keys (another owner, for an owner) |
| `remove` / `leave` | `user_id` | someone is removed by an owner / leaves (an owner, while another stays) |
| `rotate` | `epoch`, `key_commit` | the vault key moves to `epoch` (current + 1) |
| `share` | `object_id`, `member` | a note is shared with someone who isn't a member (or their role on it changes) |
| `unshare` | `object_id`, `user_id` | a note is no longer shared with them |
| `require_signed` | `from_seq` | content after log sequence `from_seq` (snapshots covering more) must be signed by its author |
| `pq_keys` | `member` | an owner writes down the post-quantum keys of someone the log already has (#79): listed as the log has them (role, account keys), now with `pq`; one person an entry |

A member is `{user_id, role, enc_public, sign_public, pq?}` (`role` as in
§5; in `share`, `editor` or `viewer`; a role an app doesn't know is kept as
written and verifies, §11). `pq` is `{kem_suite, kem_public,
ml_dsa_public}`, the person's post-quantum keys (§4.1), in `create`, `add`,
`rekey`, `share` and `pq_keys`, never in `checkpoint`. The signature is
Ed25519 over `statement("notekpr/v1/sig/member-log", [vault_id,
seq:u64be, prev, signer, signed_at:i64be, body])`, where `body` is a
length-prefixed encoding of the fields (never JSON; a member's `pq` adds
four parts after its four, `"pq"`, the suite as u16be and the two keys,
only when present); `pq_signature` is ML-DSA-87 over the same statement. An
entry's hash is BLAKE3 (derive-key mode, context `notekpr v1 member-log
entry`) over its fields and signature, and its `pq_signature` after it
when there is one (entries without either hash as before). A key
commitment is BLAKE3 (context `notekpr v1 vault key commitment`) over
`statement("key", [vault_id, epoch:u32be, key])`.

**Post-quantum keys in the log (#79).** The rules, for every entry:

1. once the log has the signer's post-quantum keys, both halves are
   required (§4.1);
2. an entry that gives its own signer's keys (`create`, or a `pq_keys`
   naming the signer) is checked with the key it gives;
3. keys never change, nor go: someone listed again with the same account
   keys has the same post-quantum keys, and once the log had keys for
   someone, every later listing of them with account keys carries some
   (an account reset brings its own); a second `pq_keys` for someone who
   has them is refused;
4. an owner with keys makes owners only of members with keys;
5. a `pq_signature` by a signer without keys in the log is refused (rule 2
   aside).

So once every owner of a vault has keys in its log, nobody can continue the
log by forging Ed25519. A vault made from 1.3.0 on starts with its
creator's keys in `create`; one from before gets them with `pq_keys`
entries, its owner's own first.

The server appends the entry that comes with a membership or key change in
the same transaction, after checking that it continues the log, is signed by
the caller, says exactly what the request does, gives post-quantum keys only
as the server has them for that person, and passes the very rules clients
verify the log with (`LogState`, the whole log checked again first: an
entry they'd refuse must never get in, since nothing after it could mend
it; `400` otherwise, `409` if the log moved on meanwhile or doesn't verify).
`pq_keys` entries go through `POST /vaults/{v}/log`, owners only. Once a vault has
a log, changes without an entry are refused with `409` (leaving excepted).
An owner's removal carries two entries, signed one after the other: the
`remove` (`RemoveMemberRequest.log_entry`) and, continuing it, the new key's
`rotate` (in its `rotation`). Clients:

* verify the whole log, and that it still contains the head they verified
  before (no rollback, no rewritten history): on this device, or on any of
  the person's apps, which keep each vault's head in the synced preferences
  (`log_heads`: vault id → `{seq, hash}`), so an empty log for a vault one
  of them saw with entries is refused too;
* check every vault key they hold against its epoch's commitment (epochs from
  before a checkpoint have none) and don't use a key that fails, nor one not
  checked yet: keys are checked before anything uses them, against the log
  fetched then or, when the server won't give it, the copy verified last
  (a browser kept usable offline stores it with the keys). Without either,
  the vault waits;
* as an owner, act (give or rotate keys, start the log, require signatures)
  only on the log as fetched and verified just now; wrap vault keys only for
  members the log lists with that role and key, and pin a pending member's
  keys (`rekey`) before granting them; wrap a note's keys only for people
  the log has it shared with (`share`, that role and key), leaving out
  (`without`) anyone else the server lists;
* as someone a single note is shared with (who doesn't see the log), take
  a note key only from an owner `signer_proof` shows: starting at the log's
  first entry, signed by whoever the client pinned for that vault the first
  time, every entry signed by someone the proof already made an owner, with
  the key it pinned for them; the grant is verified with that key. Without
  a proof (a signer who is no owner, a vault without a log, an older
  server), from no one;
* as the owner of a vault without a log, sign a `checkpoint` when they open it;
  as an owner of a log without `require_signed`, sign a `share` for every
  note already shared (keys checked against pins), then `require_signed` with
  the vault's current head. New vaults get `require_signed` from 0 with
  their creation (`signed_from_start`), before anything is written to them;
  if the server didn't store it, the app that made the vault signs it right
  after, from 0 too, never from a head the server names;
* check the post-quantum keys the log gives people — every key pair it
  ever gave, people gone since and its creator included — against their
  own and their pins (`pq_pins`, §4.1): keys that came with an account key
  they pinned must be the ones pinned (others are refused like a changed
  key; an account reset brings its own, pinned anew once its new account
  key is accepted), and keys with no pin yet are pinned (#79);
* as an owner, once the server takes hybrid signatures (§4.1), write down
  the keys of everyone the log lists without them (`pq_keys`), its own
  first, then other owners', members' and those of people notes are shared
  with — as the server shows them, their signatures checked with the
  account key the log pins and their hash against `pq_pins` —, when it
  opens the vault (again an hour later, or once the log has moved, for
  people who had none); sign with both halves once the log has its own
  keys; list people with their keys in `add`, `share` and `rekey` (an
  invitation is completed only with them); and seal keys to the KEM keys
  the log has for someone, which the server must show too (otherwise
  nothing is sealed to them);
* sign every update and snapshot (§6), and check what they receive: content
  after `from_seq` must be signed — all of it when `from_seq` is 0, whatever
  position the server gives it (no content is at 0) — and a signature must
  verify with a key the
  log ever pinned for the author while they could write the vault (or, for a
  single note, while it was shared with them as an editor). Content by an
  author the client's copy of the log doesn't know is kept aside (the sync
  cursor stops before it) until the log is reloaded, then checked again;
  what still fails is refused, never applied.

The server refuses unsigned content once the requirement is set, and content
whose signature doesn't verify with the caller's account key. Single-note
shares (`POST`/`PATCH`/`DELETE …/objects/{o}/shares…`) carry their `share`
or `unshare` entry (a recipient removing a note from their own list doesn't
need one).

### 5.3 Quick notes (Personal storage)

Each person may have one vault of the kind `quick_notes`: their **Personal
storage**, for what is theirs alone rather than a vault's — their quick
notes, and in its index their saved shapes (§1, root map `library`). Apps
show the quick notes as such, never as a vault (they are flat and keep no
trash — both up to the apps, as the server sees no paths). The wire keeps the
names `quick_notes` (the kind, the settings and allowances below). The
server makes sure it stays the person's own and the notes few:

* Nobody else is ever added: members (people or agents) and single-note
  shares are refused (`400`), and so is starting to share a note's key
  (`PUT …/objects/{o}/key` other than `private`). No comments (`403`); their
  name and settings stay as made (`PATCH /vaults/{v}`: `400`).
* They hold at most `note_limit` notes — the owner's `quick_note_allowance`,
  else the instance's `quick_notes_per_user` (default 20, §9) — and take at
  most `storage_limit_mb` — the owner's `quick_notes_storage_allowance`, else
  `quick_notes_storage_mb` (§9), not the limit per vault: the Personal
  storage's limit, saved shapes included. Notes are the
  objects other than the index and comments that aren't deleted for good;
  the first write of a new one (its own key, `PUT …/objects/{o}/key`, or a
  pushed update) beyond the limit is refused: `403 limit_reached` for the key,
  `quick_notes_full` for an update in a push. Clients keep the note and try
  again once there's room (a note purged, a larger limit, a new connection).
  Lowering the limit takes nothing away.
* They count against no vault limit (`max_vaults`, `vaults_per_user`), and
  the admin API's counts leave them out.

A note leaves by moving to a vault — a client-side copy: the new note (and
the attachments it links to) is encrypted for that vault, and the original
is deleted for good (`DELETE …/objects/{o}`) only after the server
acknowledged the copy — or by being deleted for good.

### 5.4 Keys someone who left still knows

When an owner removes someone, the new keys come in the same request
(§5, §5.1). Everyone else who loses access can't renew a key — only an
owner can — so the server marks the key, and the owners' apps rotate it as
soon as they see the mark:

| What happens | Marked |
|---|---|
| A member who had the vault key leaves (an owner too), or deletes their account | the vault key |
| An agent is deleted | the key of every vault and note it held |
| Someone removes a note shared with them from their list | that note's key |
| A shared note is deleted for good (its shares end) | that note's key, listed once the note is brought back |

Owners see the marks in `GET /vaults` / `GET /vaults/{v}`:
`rotation_pending` and `notes_rotation_pending`. Their apps look when they
open a vault, on `members_changed`, and on a note's `shares_changed` (which
the server also sends when a marked note is brought back), and rotate:
`POST …/keys/rotate` for the vault key (every note's key moves with it), or
`PUT …/objects/{o}/key` (a rotation) for a note. Any new epoch of that key
clears its mark; when several owners' apps rotate at once, one wins and the
others get `409` and find the mark gone. Until then, writes go on under the marked key: a removed
person could read them only if the server handed them the ciphertext.

### 5.5 Drawings

A drawing is an object like a note (its own key, its encrypted log); only
its content differs (`crates/core/src/drawing.rs`). The server learns which
objects are drawings, and nothing more of them: whatever creates an object —
its first key (`PUT …/objects/{o}/key`) or the pushed update that makes it —
says `kind: "drawing"` (`note`, the default, is left out). It is kept from
then on and never changes; the index and comments are never drawings. Apps
take it from the object's index entry.

**Content.** The drawing's document holds Excalidraw's elements (root map
`elements`: id → the element's properties), its settings (`settings`:
`appState` keys such as `gridModeEnabled`) and its pictures (`files`: file
id → `{mimeType, id, created, attachment}`). A picture is a file of the
vault — an attachment like any, named by `attachment` — rather than
Excalidraw's `dataURL` inside the drawing; drawing files written out
(`.drawing`, Excalidraw's JSON under the `type` `notekpr-drawing`) hold
pictures as `dataURL`s, and apps make the pictures of a file that comes in
files of the vault. Moving a drawing to another vault copies the pictures
it shows (§5.3) and names the copies. On a drawing, apps add to their
presence (`awareness`, §7, encrypted) `pointer: {x, y, laser, down}` (in the drawing's
coordinates) and `selected` (element ids), sent at most every 50 ms; both
are left out elsewhere.

**How many.** Drawings belong to vaults, and each vault may hold
`drawing_limit` of them (`GET /vaults`) — its own `drawing_allowance`, set
by administrators like its storage limit (`PATCH /admin/vaults/{id}`), else
the instance's `drawings_per_vault` (unlimited by default, §9) —, whoever
makes them. Drawings count until deleted for good (in the trash they still
count). A new one beyond the limit is refused: `403 limit_reached` for its
key, `drawings_full` for the update making it in a push; bringing one back
(`…/restore`) needs room too. Apps keep the drawing and send it again once
there may be room (one deleted for good in that vault, the vault list
reloaded — a limit may have changed —, a new connection). Lowering the
limit takes nothing away. Moving a drawing to another vault copies it (as
for notes, §5.3): apps check there's room there before copying anything.

### 5.6 Sharing by invitation

Nobody is put in a vault (or given a note) they didn't want, and a sharer
learns nothing from an address: every share with a person is an
invitation, which they accept or decline; only then does an owner's app
add them, as in §5 and §5.1, with the invitation's id. One's own agents
join without one (they're the person's).

| Endpoint | Role |
|---|---|
| `POST /vaults/{v}/invitations` `CreateInvitationRequest {id, object_id?, user_id? \| email?, role, created_at, signature, with_comments?, pq_signature?}` | owner; never in quick notes (`400`). `object_id`: to one of its notes, whose sharing has started (a fresh key, §5.1; `409` otherwise), as `editor` or `viewer`; else to the vault, as `admin`, `editor` or `viewer` (never `owner`: owners are made from members, `400`). Whom: `user_id`, someone the caller may look up (`GET /users/{id}`; anyone else `404`, one's own agents `400`: they join directly), or `email`, anyone's address (lowercased, trimmed). The answer is the same whether an address has an account or not; someone named by account who is in already is refused (`409`). `id` is the app's (`random_id`), `created_at` its time (ms, within a day of the server's), `signature` the caller's (below); `with_comments` (notes only): the note's comments so far go with it. An open invitation to the same vault or note for the same account or address is refused (`409`: cancel it first). At most `invitations_pending` of the caller's wait at once and `invitations_per_day` go out a day (§9; `403 limit_reached`). `201 SentInvitation` |
| `GET /invitations` | `InvitationsResponse {received, sent}`: invitations to the caller (by account, or by their e-mail address) not answered yet, and those they accepted that wait to be done — `ReceivedInvitation {id, vault_id, object_id?, from, user_id? \| email?, role, created_at, expires_at, signature, accepted, with_comments, pq_signature?, acceptance_pq}`, `from` being who invited them with their account key (without their address for a note) —; and those to the vaults the caller owns and their notes, by any owner — `SentInvitation {id, vault_id, object_id?, user? \| email?, role, invited_by, created_at, expires_at, signature, accepted?, with_comments, pq_signature?}`, `accepted` (`{user, accepted_at, signature, pq_signature?}`, with their account key) once they accepted; `acceptance_pq`: the caller's acceptance has its second half. Agents get both empty |
| `POST /invitations/{id}/accept {signature, pq_signature?}` | the person it is for (`404` for anyone else): their signature on accepting (below), checked with their account key (`409` before they have one). It waits `invitation_days` again, for an owner's app. Someone who has access already just ends it |
| `PUT /invitations/{id}/pq-signature {pq_signature}` | the second half (#79) of the caller's own signature on one made before: its inviter's, while it is open; or the acceptance's, by whoever accepted it, while it waits for an owner's app (`404` for anyone else, or one ended or expired). Checked over the same statement with the caller's stored keys (`400` otherwise); a half it has already stays |
| `POST /invitations/{id}/decline` | the person it is for: gone for them — and for the owners it looks unanswered, until it expires; they aren't told. Also takes back an acceptance |
| `DELETE /vaults/{v}/invitations/{id}` | owner: cancel it |

The vault's or the note's name isn't in an invitation: it is encrypted,
and the person has no key yet. They see who invites them, and to what kind
of thing, as what.

**Signatures.** The inviting owner signs `statement("notekpr/v1/sig/invitation",
[id, vault_id, "vault" | "note", object_id | "", invited_by, "user" | "email",
user_id | address, role, "with comments" | "", created_at:i64be])` with their
account key; the person accepting signs `statement("notekpr/v1/sig/invitation-accept",
[the same fields…, created_at:i64be, user_id])`, `user_id` being theirs
(`crates/core/src/invitation.rs`). Both may carry a second half,
`pq_signature`: ML-DSA-87 by the signer's account key over the same
statement (§4.1, #79), which apps add once the server takes hybrid
signatures. The server checks each with the keys it has (a second half from
someone who hasn't published their post-quantum keys is refused), to keep
out what can't be used. An owner's app adds someone who
accepted (`invitation::check_accepted`) only on the vault's log as fetched
and verified just now, and only if:

* the invitation is signed with the key the log pinned for its inviter,
  who is an owner in it now — with both halves where the log has the
  inviter's post-quantum keys;
* it is at most 90 days old (`created_at`), whatever the server says of
  its expiry;
* whoever accepted is the account it named (one invited by account), their
  account key verifies, and so does their acceptance with it — with both
  halves, checked with their post-quantum keys (the log's for them, or the
  server's checked as before sealing, §4.1), which the entry that adds them
  then lists; once the server takes hybrid signatures, nobody is added
  without them;
* that key is the one the app pinned for them, if it pinned one: otherwise
  the owner compares fingerprints first (the apps show it), and only then
  is it added.

Who has an address is the server's word: for an invitation by address,
nothing but the server ties the account that accepts to the address, so
the apps say who accepted which one (security.md, residual risks 8).

It then pins their key (if new), wraps the vault's key (or the note's,
with a grant signature, §5.1) to it and signs them into the membership log
(`add` or `share`), sending the invitation's id along; for a note invited
`with_comments`, it then carries the comments so far (§6.1). Apps of the
person invited check an invitation's signature with its inviter's key (and
the one they pinned for them, if any) before offering to accept it, and
pin it on accepting; a second half it carries must verify with the
inviter's post-quantum keys where they pinned them (one it lacks is still
taken, #84). The apps of whoever signed an invitation or an acceptance
from before add its second half (`PUT …/pq-signature`) once the server
takes hybrid signatures — an inviter's before it writes its own keys into
a log —, since owners' apps need both from then on: only to those made
before one of the person's apps first saw the server take them
(`hybrid_seen_at` in the synced settings, the earliest any copy says, and
a browser's own note of it), and never to one made after 2027-03-01: a
server can hide the settings that say when, and the backfill ends then
whatever they say.
Theirs from since have both halves already, so one without isn't theirs:
signing it would complete someone else's forgery. Those from before are at
most 90 days old, so this ends with them. Accepting with both halves, an
app publishes its own post-quantum keys first.

**Live.** `user_event invitations_changed` (§7) goes to the person an
invitation is for (when it comes, is cancelled or done; for an address,
to whoever has it now) and to the vault's owners (when it is made,
accepted, cancelled or done) — never to the owners when someone declines.
Owners' apps add whoever accepted at once if they're open, otherwise when
they next start; the person sees it waiting meanwhile.

**Ending.** An invitation ends when it is done, cancelled or expired, or
its inviter stops being an owner of the vault; its address is then
forgotten. The server keeps an ended one, without it, for a day (the daily
limit counts it), then deletes it.

### 5.7 Public links

An owner can make a note readable by anyone who has its **public link**,
without an account. The link carries the key; the server stores and hands
out an encrypted **copy** of the note, which it can't read. The copy holds
the note's name (not its folder), icon and text, and the files it shows or
links to — never its comments, history, other notes, members or anything
else of the vault. Whoever made the link keeps it current: their apps put
up a new copy whenever the note changes, whoever changed it (below). Notes
in quick notes can't be made public (`400`: they are never shared), nor can
a note shared on its own with someone who can edit it, and a public note
isn't shared on its own with an editor (`409` both ways): such a person,
who can't see the vault's other files, could otherwise link one into the
note and have it published.

**The link.** The owner's app makes two random 32-byte secrets: the *read
key* `R`, and the *signing seed* `W` of an Ed25519 key pair whose public key
is `P`. The link's id is `hex(BLAKE3-derive-key("notekpr v1 public link id",
P)[..16])`, and the link is

    <server>/p/<id>#<R, base64url without padding>

The part after `#` never reaches the server (browsers don't send it). The
app seals `R || W` under its person's own account key — `seal_sym(account
sym key, 0, PublicLink, [user_id, vault_id, object_id, id])`, the
`key_envelope` — and only they get it back: nobody else, members and
owners included, ever holds the link's keys. A note has at most one link.
Turning it off deletes it, and the server keeps its id so it can never be
made again; turning it on again makes a new link.

**The copy.** A `PublicNote` (JSON, `crates/core/src/public.rs`): `{v: 1,
title, icon? | picture?, text, files: {<file id>: {name, mime, size, of}},
gone?, published_at}`. `title` is the note's name without `.md`; `icon` and
`picture` as in shared notes' metadata (§2); `text` the Markdown source with its internal links rewritten
(below); `gone: true`, with no text or files, while the note is in the
trash. It is encrypted as `seal_sym(R, 1, PublicCopy, [id])` and signed
with `W`: Ed25519 over `statement("notekpr/v1/sig/public-copy", [id,
ciphertext])`. Each file is `seal_sym(R, 1, PublicFile, [id], bytes)`, and
its id is the BLAKE3 hash of that ciphertext (hex), so the signed copy
vouches for its files and a file can't be stored twice under one id. `of`
is the vault's attachment it was made from (attachments never change), so
the maker's apps reuse a file stored already instead of uploading it again.
A note that was ever shared on its own with someone who could edit it, as
far as the vault's verified membership log goes back, carries no files:
they couldn't see the vault's other files, but may have linked one into
it, to be published later. Its links to files then read as their text.

**Links in the text.** Before encrypting, the app rewrites every internal
link and embed — wiki and Markdown links, reference definitions (`[x]:
path`, the address also on the next line), and the `src` and `href` of
HTML (a tag also across lines), anywhere but in code: in quotes, lists and
nested lists, and inside another link's label — so that no folder or
other note's name the reader can't see is in the copy: a
link or embed that finds one of the vault's attachments becomes one to its
file, by the file's id with the attachment's extension (`<file id>.png`),
and keeps its text; any other internal link (a note, a drawing, a folder,
nothing) becomes its text alone — the alias if it has one, else the
target's name without its folder; a reference definition or an HTML
address that finds no file becomes an empty one. A link to a heading of
the note itself stays. Web and mail links, and code, stay as they are.

**Keeping it current.** The apps of the owner who made the link (browser,
desktop app, CLI: `notekpr sync` and the commands that change notes) put
up a new copy when the stored one no longer matches the note — its name,
icon, text, files, or whether it is in the trash —, once they have caught
up with the vault's log and their own changes to the note are
acknowledged: 3 s after the last change (while changes keep coming, at
most every 30 s), and when they start. Each copy names `covers_seq`, how
far in the vault's log the app was; the server keeps it only if the stored
one doesn't cover more. While none of those apps runs, the page shows the
last copy, with its date. The apps never put up a copy for a link the
person turned off on them, or that their synced settings say they turned
off (they keep its id there, and never forget one), nor for one whose
`key_envelope` doesn't open for that note.

| Endpoint | Role |
|---|---|
| `POST /vaults/{v}/objects/{o}/public` `CreatePublicLink {id, verify_key, key_envelope}` | owner, while the instance allows public notes (`403` otherwise, §9); a note of a vault that isn't quick notes (`400`; a drawing, the index or comments `400`; a note the vault doesn't have `404`), with no link yet (`409`), not shared on its own with an editor and with no open invitation to it as one (`409`). `id` must be derived from `verify_key` (`400`) and never used before (`409`). Readers get nothing until a first copy is stored. `201 PublicLinkInfo` |
| `PUT /public/{id}/files/{file}` body: the encrypted file | whoever made the link, while they own the vault (`403` for other members, `404` for anyone else): `file` must be the BLAKE3 hash of the body (`400`); again: nothing to do. At most `max_attachment_mb`; counts against the vault's storage and the person's daily writes (`vault_full`, `write_limit`, as attachments do) |
| `PUT /public/{id}/copy` `PublicCopyUpdate {copy, signature, files, covers_seq}` | whoever made it, as above: the new copy. `signature` must verify with the link's key (`400`); `covers_seq` at most the vault's head (`400`) and not below the stored copy's (`409`). Each file in `files` must be stored (`409`, naming the missing ones); stored files not in it are deleted. At most `max_snapshot_kb`; counts like a file. Announced to members (`object_event public_changed`, §7) |
| `DELETE /vaults/{v}/objects/{o}/public` | any owner: turns it off; the copy and its files are deleted at once. Allowed while the server is read-only (it takes access away, §9) |
| `GET /vaults/{v}/public` | member: `PublicLinksResponse {links}`, the vault's public notes: `PublicLinkInfo {object_id, id, created_by, created_at, updated_at?, covers_seq?}`, and for whoever made it also `verify_key`, `key_envelope` and `files` (the ids stored) |
| `GET /public/{id}` | anyone, without signing in (per-address limits only): `PublicCopyResponse {id, verify_key, copy, signature, updated_at}`; `404` if there's no such link, no copy yet, or the instance doesn't allow public notes now |
| `GET /public/{id}/files/{file}` | anyone: a file stored for the link — those its copy names (the others go when a copy no longer names them), and any put up for its next copy — as stored (`application/octet-stream`); `404` otherwise |

The page at `/p/{id}` is the web app, which shows the copy in its reading
view, without signing in. It checks that the id in the address is derived
from `verify_key`, then the signature, then each file's hash, before
decrypting anything with `R`; what doesn't check out shows as a damaged
link. Web and mail links work as in the app; pictures, videos and sounds
show in place, and other files download (`application/octet-stream`),
never opened as pages. The server answers `/p/…` with `X-Robots-Tag:
noindex`.

A link ends — deleted as when turned off — when its note is deleted for
good (undoing that doesn't bring it back), its vault is deleted, or whoever
made it stops being an owner of the vault. A note in the trash keeps its
link, its copy `gone`. A note moved to another vault leaves its link
behind, with the note left there. An administrator can take a link down
(§9). When an administrator allows public notes again (§9), every link
shows nothing until its maker's apps put up a new copy, so nothing that
went stale meanwhile shows.

## 6. The encrypted log

Each vault has one monotonically increasing sequence counter. Every accepted
update, every purge and every undone purge consumes one sequence number. The server writes and
publishes while holding a single write lock, so **subscribers always observe a
vault's events in strictly increasing order without gaps.** During an update
two servers share the database for a moment, but only one writes and
serves live connections: the one holding the database's writer lease
(operations.md §7).

| Endpoint | Notes |
|---|---|
| `POST /vaults/{v}/updates {updates: [{object_id, client_update_id, payload, signature?, kind?}]}` → `{results, head_seq, rejected?}` | editor/owner. Idempotent per `client_update_id`: a retry returns the original `seq`. Objects are created on first write. An update that can't be stored on its own merits is refused alone and listed in `rejected: [{client_update_id, object_id, code, message}]` with `code` `too_large` (over `max_update_bytes`), `purged` (the object was permanently deleted), `stale_key` (encrypted with an outdated key: reload keys, re-encrypt, send again), `unsigned` (the vault requires signed content, §5.2), `bad_signature` (not signed with the author's account key), `quick_notes_full` (a new note in quick notes holding as many as they may, §5.3: kept by the client and sent again once there's room), or `drawings_full` (a new drawing in a vault holding as many as it may, §5.5: kept likewise); the rest of the batch is stored. An update that makes an object says what it is (`kind`, §5.5). Malformed requests, a batch over 500 updates and missing write access still fail the whole push, and so does a vault at its storage limit (`507 vault_full`, §9), unless the batch would store nothing (retries of updates it has are answered as usual). (Servers before this answered `413` / `409` / `412` for the whole batch; clients handle both.) |
| `GET /vaults/{v}/changes?since=S&limit=N&snapshots=true` | `ChangesResponse {updates, snapshots, purged, restored?, head_seq, has_more, next_since}`. `purged` / `restored`: `{object_id, seq}` of objects deleted for good, and of those whose deletion was undone (below), in `(S, page end]`; apply them in `seq` order. For any object whose latest snapshot covers part of `(S, head]`, the snapshot is returned **instead of** the updates it covers. Request further pages with `since=next_since&snapshots=false`. Every page also holds the snapshots *carrying* changes (below) stored while the head was within it, so each catch-up passes them once. |
| `GET /vaults/{v}/objects/{o}` | `ObjectState`: latest snapshot + updates after it |
| `POST /vaults/{v}/objects/{o}/snapshots {snapshot_id, covers_seq, payload, signature?, carries?}` | editor/owner (`409` unsigned where signatures are required, `400` for a bad signature). `404` if the object doesn't exist yet or was purged (a snapshot never creates an object), `409` for a `snapshot_id` already used, `413` over `max_snapshot_bytes`. Store a compaction (`payload` = encrypted full state). Updates covered by the *previous* snapshot are pruned — one generation is always kept so a bad snapshot is recoverable. One snapshot per person and note per `snapshot_cooldown_secs` (an instance setting, §9; default 30 s; `429` otherwise); none in a full vault (`507 vault_full`). `carries: true`: the state holds changes the log doesn't have — an update too large to push (`too_large`), which a client sends this way instead; the server sends the snapshot to everyone subscribed (`snapshot`) and with catch-ups (above), and its retention keeps the newest such snapshot of each note. |
| `GET /vaults/{v}/objects/{o}/snapshots[/{id}]` | revision history, newest first (when stored); default retention 100 per object (the 100 covering the most), never fewer than 2 |
| `DELETE /vaults/{v}/objects/{o}` | owner and admins (editors get `403`: they move things to the trash, in the index): delete for good (emptying the trash), with its comments. Not allowed for `index`. It is gone for everyone at once (`purged`: nothing of it is served, pushes to it are refused as `purged`, the people it was shared with lose it), but the server keeps its data for `purge_undo_days` (an instance setting, §9; default 30), so it can be undone; repeating the call meanwhile changes nothing (`204`). After that the data is deleted, and the call answers `404`. |
| `POST /vaults/{v}/objects/{o}/restore` | owner and admins: undo deleting it for good while the server keeps it (`404` otherwise; `507 vault_full` in a full vault, as it counts again; `403 limit_reached` for a drawing while its vault holds as many as it may, §5.5). It is back for everyone with its history and comments, though shared with nobody: subscribers get `restored`, catch-ups list it in `restored`. Clients that dropped it fetch its changes again from the start (`GET …/objects/{o}/changes?since=0`, every page) and don't move their `vault_seq` past the undo before they have (§6, client rules). While it was kept, its document key moved on with every rotation of the vault key (§5.1), so no key a removed member knew comes back with it. |
| `GET /vaults/{v}/purged` | owner and admins: what was deleted for good and can still be undone, newest first: `[{id, attachment, purged_at, kept_until}]` (ids only; clients name them from the entries they keep in the index, marked `purged`, until the server let go of the data). |
| `PUT/GET/DELETE /vaults/{v}/attachments/{id}` | raw encrypted bytes (`application/octet-stream`). Upload: editor/owner; immutable: `201` when stored, `200` for a retry (same id and size), `409` for the same id with another size, `507 vault_full` in a full vault, `503 unavailable` while the server's file store can't be reached (try again; nothing was stored). Download: vault members only, never people a single note is shared with. Delete (for good, emptying the trash): owner and admins; kept for the undo period like notes. |
| `POST /vaults/{v}/attachments/{id}/restore` | owner and admins: undo deleting an attachment for good, while it is kept (`404` otherwise; `507 vault_full` in a full vault). |

**Client rules**

* Sign every update and snapshot with your account key (§5.2): updates over
  `statement("notekpr/v1/sig/update", [vault_id, object_id, payload])`,
  snapshots over `statement("notekpr/v1/sig/snapshot", [vault_id,
  object_id, covers_seq:i64be, payload])`. `Update` and `Snapshot` carry the
  `signature` (null for content from before signing).
* Encrypt every update with purpose `Update` (snapshots: `Snapshot`) and context `(vault_id, object_id)`, always using the **current** epoch. The server refuses older epochs as `stale_key` (in a push, that update is listed in `rejected`; a snapshot gets `412`) and unknown newer ones with `400`: reload keys, re-encrypt pending changes and send them again.
* Pages of `/changes` are bounded by row count (`limit`, at most 5000) and by size (16 MiB of update payloads); keep requesting while `has_more`.
* Apply updates idempotently (CRDT). Track `vault_seq` = highest sequence received (updates, acks, purges, undone purges, `synced.head_seq`).
* After `restored` (live or in a catch-up), fetch the object's changes from the start and apply them; until every page is in, keep `vault_seq` before the undo's `seq`, so that a reload or reconnect delivers it again and the fetch is retried. Don't snapshot the object meanwhile.
* Deleting for good keeps the index entry, marked `purged` (with `trashed`), while the server keeps the data: it shows only in the trash's list of what can be undone. Undoing removes the mark (the entry is back in the trash). Once an entry's undo period is over and `GET …/purged` no longer lists it, the owner's or an admin's client removes it from the index.
* A snapshot's `covers_seq` must be ≥ 1 and ≤ the client's `vault_seq` at the time it encoded the state, and the client must have applied every update of that object up to there. REST push responses do not advance `vault_seq` (they can overtake other clients' updates); a REST-only client therefore catches up via `/changes` before creating a snapshot.
* Compact when an object has accumulated many updates (clients use ~200) or after an editing session ends; add random jitter.
* An update larger than `max_update_bytes` that can't be split goes out as a snapshot of the object with `carries: true` (if the state fits `max_snapshot_bytes`); once stored, the update is done. Updates after it then reach everyone, as their CRDT dependencies arrive with it.
* Persist unacknowledged updates and retry them with the same `client_update_id` after reconnecting.
* If the server reports a `head_seq` lower than one seen before, warn the user (possible rollback/restore) and re-push local state; CRDT merging restores anything missing.

### 6.1 Comments

A note's comments (docs/comments.md) are the object **`c_<note id>`** (note
ids never contain `_`). It is not a CRDT: each update is one **record**,
appended, never changed or removed; edits, deletions and resolving are new
records. The plaintext of an update is `{"record": b64, "signature": b64}`:

* `record`: JSON `{id, author, created, kind, …, mentions?}` with `kind`
  one of `comment {body, anchor: {start: b64, end: b64, quote}}` (the yrs v1
  sticky indices of the first and last commented characters, and the text as
  it was, ≤ 300 characters), `reply {thread, body}`, `edit {target, body}`,
  `delete {target}`, `resolve {thread}`, `reopen {thread}`; bodies ≤ 10 000
  characters. `mentions` (comment, reply and edit only; absent when empty):
  the user ids of the people the body mentions (`@Name`), at most 50, each
  once — an edit's replace the comment's. Clients notice mentions of their
  own user in the records they sync; the server can't see them;
* `signature`: Ed25519 by the author's account key over
  `statement("notekpr/v1/sig/comment", [vault_id, note_id, record])` —
  over the content, so a record still verifies after it is encrypted again
  under another key.

It is encrypted like the note's content: the note's document key (§5.1), else
the vault key; the server checks the epoch against the note's key
(`stale_key` as usual). Clients fold the records in log order: an `edit`
counts only from the target's author, a `delete` from its author or a vault
owner, and only records whose signature verifies with a key they know for
the author (members: the membership log, which lists every member's keys and
the people notes were shared with; others: pinned keys) change anything.

The server lets **anyone who can read the note** write its comments object —
vault members of any role and people the note is shared with — except
viewers while the vault's `viewers_comment` is off (`403`), and only for a
live note (`404`). It refuses snapshots of it (`400`), records over 64 KiB
(`too_large`), deleting it on its own (`400`) and sharing it on its own
(`400`); purging the note purges its comments. Reads follow the note:
`/objects/{note}/changes` and per-note subscriptions include `c_<note>`, and
for people the note is shared with only records under a key from
`share_from` on. So when a note is shared, its earlier comments stay the
members'; the sharer's client may encrypt them again under the note's new
key (they keep their authors' signatures), which `share_from` in
`VaultKeysResponse` lets it tell apart.

## 7. WebSocket `/api/v1/ws`

JSON text frames, tagged with `"type"`.

Client → server: `auth {token, app?}` (`app` as in the `Notekpr-App`
header, which browsers can't set on a WebSocket; must be first, within
10 s; a session the server doesn't know gets `error {code: "unauthorized"}` and the connection
closes — the only way a browser learns why, so clients sign out on it),
`subscribe {vault_id, since?, object_id?}`, `unsubscribe {vault_id, object_id?}`,
`push {vault_id, updates}`, `awareness {vault_id, object_id, payload}`,
`ping {nonce}`.

Server → client: `ready {user_id, session_id, conn_id}`,
`mode {read_only?}` (right after `ready`, and whenever it changes: `manual` while the server refuses changes, absent when it accepts them; older servers also said `storage_full`),
`vault_full {vault_id, full, server?}` (the vault reached its storage limit, or has room again; `server: true`: full because the server's storage is, so every vault is; after `subscribe` to a full vault before `synced`, then whenever that changes — also on single-note subscriptions, §9),
`changes {vault_id, changes}` (catch-up pages after `subscribe` with `since`, and after falling behind: below),
`synced {vault_id, head_seq, object_id?}`, `update {vault_id, update}`,
`ack {vault_id, results, rejected?}` (your own pushes, delivered in log order; `rejected` as for the REST push),
`snapshot {vault_id, snapshot}` (a snapshot stored with `carries: true`, §6),
`snapshot_created {vault_id, object_id, snapshot_id, covers_seq}` (every snapshot stored),
`purged {vault_id, object_id, seq}`, `restored {vault_id, object_id, seq}` (deleting it for good was undone, §6),
`awareness {vault_id, object_id, from_user, from_conn, payload}` (empty payload = that connection left),
`vault_event {vault_id, event}` (`members_changed`, `key_rotated`, `meta_changed`, `deleted`, `access_revoked`, `role_changed`),
`object_event {vault_id, object_id, event}` (`shared`, `key_rotated`, `meta_changed`, `shares_changed`, `access_revoked`, `deleted`; to members only: `public_changed`, a note's public link made, turned off, taken down or given a new copy, §5.7),
`user_event {event}` (`device_pending`, `devices_changed`, `vaults_changed`, `shares_changed`, `invitations_changed` — §5.6 —, `session_revoked`),
`error {code, message, vault_id?, retry_after?}` (`retry_after`: seconds,
with `write_limit` and `suspended`), `pong {nonce}`.

Only `update` and `awareness` skip the connection they came from (your own
pushes come back as `ack`); `snapshot` and `snapshot_created` reach every
subscriber, the author's own connection included. A subscriber that falls too
far behind live events gets the gap replayed from the log as `changes`, then
`synced` again; awareness, `snapshot_created`, `vault_event` and
`object_event` messages missed in the gap are not replayed, but a
`vault_full` saying whether the vault is full now comes before that
`synced`.

While the server is read-only (`mode` with `read_only`), pushes get `error
{code: "read_only", vault_id}`; clients don't push then, keep their edits
(stored as unsent changes), and send everything as soon as a `mode` without
`read_only` arrives — no polling or backoff. A push refused just as read-only
began may arrive before that `mode`: clients send it again with the next
`mode` without `read_only`, or after a while if none comes. Reading,
subscribing and presence keep working.

A full vault works the same way, for that vault only: `vault_full {full:
true}` arrives before `synced` when subscribing, and when a write fills it;
pushes to it get `error {code: "vault_full", vault_id}`. Clients keep its
edits and don't store revisions there, and send everything when `vault_full
{full: false}` arrives — when something in it was deleted for good, or its
limit was raised. While the server's storage is full, every vault is
(`server: true`); apps say so once rather than for each vault. They forget what they knew when they subscribe again (a
new connection), as the server says it afresh. Other vaults go on as
usual.

When the server shuts down to be started again (an update), it closes every
connection with code **1012** ("service restart", `CLOSE_RESTARTING`) before
it exits. Clients then reconnect soon — about every second, jittered, for up
to a minute — rather than backing off as after a failure, and may show the
connection as briefly *connecting* rather than *offline*. Any other close, or
a connection that just drops, is a failure: reconnect with backoff.

Only the server writing to the database serves live connections (§6). The
next version, started beside it for an update, holds a new connection's
upgrade until it writes, at most 10 s; then — and a server that handed over
at once — it accepts the connection and closes it with 1012 right away,
before `ready`.

A client must subscribe to a vault before pushing to it over the socket.
Awareness payloads are encrypted by clients (purpose `Awareness`); the server
only relays them. Limits per connection:

* pushes and (un)subscriptions share a budget (20 per second, bursts of
  400); beyond it the server answers `error {code: "rate_limited"}` and drops
  the message, so clients keep the changes pending and retry;
* at most 200 subscriptions; another one gets `error {code: "bad_request"}`
  ("too many subscriptions");
* awareness: 30 per second, bursts of 60, payloads ≤ 16 KiB, `object_id` ≤ 64
  characters, and only where the connection is subscribed; anything else is
  dropped without an answer;
* messages and frames up to 2 × `max_update_bytes` + 1 MiB (a larger one
  ends the connection); binary frames get an `error`.

And per person — an account with its agents, over all their connections:

* at most 50 connections at once; another `auth` gets `error {code:
  "rate_limited"}` and the connection closes (clients reconnect with
  backoff, as after any failure);
* each push counts as a request against the person's request rate, like a
  REST call (§9), and (un)subscriptions share a budget of their own (20 per
  second, bursts of 1000: a reconnect of many tabs subscribes to every
  vault at once); beyond either, `error {code: "rate_limited", vault_id?,
  retry_after}`, the message dropped. Clients keep the changes pending and
  send them — or subscribe again — after `retry_after`;
* awareness: 60 per second, bursts of 120, dropped beyond;
* a push beyond the daily write allowance gets `error {code:
  "write_limit", vault_id, retry_after}`; clients keep its changes and push
  again after `retry_after`, not before.

While the account is suspended (§9), `auth` gets `error {code:
"suspended", retry_after}` and the connection closes; a suspension ends
every connection it has the same way. Clients don't reconnect before
`retry_after`. (Apps older than 0.21.0 don't know `write_limit`,
`suspended` or `retry_after`; servers from 0.22.0 on tell them to update,
§11.)

The server pings every 30 s and checks the session again every 60 s; once it
is no longer valid, the server sends `user_event {event: "session_revoked"}`
and closes the connection.

**Single-note subscriptions** (`object_id` set) are for recipients of an
individually shared note: they deliver only that note's updates, snapshots,
awareness and `object_event`s (catch-up limited to document-key payloads, as
in §5.1), in positions of the note rather than sequence numbers (§5.1,
*Positions*). Awareness sent with a non-empty `object_id` reaches that note's
subscribers too, so members working on a shared note announce themselves there
as well (encrypted under the document key); clients that already know a
connection vault-wide ignore its note-level messages. When a connection closes,
the server sends an empty awareness on the vault and on every note it
announced itself on.

## 8. Agents

| Endpoint | Notes |
|---|---|
| `GET /agents`, `POST /agents {name}` | owner's agents; creation returns a client id + secret **once**; at most `agents_per_user` per owner (default 50) and `max_agents` on the server (§9; `403 limit_reached` beyond) |
| `DELETE /agents/{id}` | deletes the agent, its memberships and sessions |
| `POST /agents/{id}/credentials`, `DELETE /agents/{id}/credentials/{client_id}` | rotate / revoke secrets (revocation ends sessions) |

An agent creates its own account key (`PUT /me/account-key` with only `key`).
Its owner shares vaults with it like with any person, choosing viewer or editor.
Agents cannot create vaults, manage members, devices or agents.

## 9. Administration

Administrators are people with the admin role (`--admin`, the first person
to sign in, or made one by another administrator), with their session, and
**admin clients**: scripts and services such as a billing system, each with
a name, scopes and one or more bearer tokens (`Authorization: Bearer
notekpr_a_…`). An admin client isn't an account: it has no session, keys or
memberships, and only the routes below accept its tokens — every other route
(vaults, notes, keys, people, the WebSocket) answers `401`. Neither kind of
administrator can read anything in a vault.

Scopes (`AdminScope`): `read` (every admin client has it), `settings`,
`accounts` (disable and enable accounts, their allowances, vaults' storage
limits), `admins` (the
admin role), `clients` (admin clients). A missing scope gets `403`. People
with the admin role have every scope. On an admin-less instance
(`--adminless`) nobody signing in is an administrator (`is_admin` is
`false` everywhere, every route below answers people `403`, and the admin
role can't be given: `400`): only admin clients administer it.

| Endpoint | Notes |
|---|---|
| `GET /admin/users?email=&identity=` | `read`: accounts with kind, e-mail, owner (agents), admin and disabled flags, last sign-in, vault (member of; quick notes not counted) and device counts, `owned_vault_count`, `agent_count`, `quick_note_count`, `storage_bytes` (what the vaults they own take), `quick_notes_storage_bytes` (what their Personal storage takes), `vault_allowance`, `agent_allowance`, `quick_note_allowance`, `quick_notes_storage_allowance` (MiB, their Personal storage's), `rate_allowance` (requests per second), `write_allowance` (MiB per day), `suspended_until` (ms, while suspended), `pq_keys` (whether the account has its post-quantum keys, §4.1), `devices_not_upgraded` (its active devices without a KEM key yet), `boxes_not_upgraded` (keys handed to it still sealed with X25519 alone: of its vaults and of notes shared with it), `refused {requests, writes}` (how many of their requests the person's rate and write limits refused in the last 24 hours, kept in memory: since the server started, if that's less; below) — no content. `email` (any case) or `identity` (`issuer\|subject`, or `dev:<name>` in development mode) finds one person; `limited=true` lists only people refused or suspended in the last 24 hours, the most refused first |
| `PATCH /admin/users/{id} {disabled?, is_admin?, vault_allowance?, agent_allowance?, quick_note_allowance?, quick_notes_storage_allowance?, rate_allowance?, write_allowance?, suspended_until?}` | `accounts` (`admins` for `is_admin`): disable (ends the person's sessions and their agents') or enable (counts against `max_users`), (un)make administrator, set a person's own limits: `"default"` (the instance's), `"unlimited"` or a number (`rate_allowance` at least 1). Agents have no allowance (`400`): theirs are their owner's. A new quick-note allowance is announced to the person's apps (`vaults_changed`); their quick notes' subscribers get `vault_full` if a new storage allowance fills them or makes room. `suspended_until`: suspend the person (and their agents) until then (ms; ends their connections), or lift a suspension (a time past, such as `0`); not for agents, nor oneself (`400`) |
| `GET /admin/vaults?id=&owner=` | `read`: vaults by size, the largest first (at most 200): `AdminVault {id, owner_id, owner_name, storage_bytes, storage_allowance, drawing_count, drawing_allowance, created_at}` — never a name, member or anything in them; not quick notes (their limits are the person's, above). `id` finds the one with that id (its members read it in its settings), `owner` (an account id) those someone owns |
| `PATCH /admin/vaults/{id} {storage_allowance?, drawing_allowance?}` | `accounts`: give a vault its own storage limit in MiB, or its own drawings limit: `"default"` (the instance's `storage_per_vault_mb`, `drawings_per_vault`), `"unlimited"` or a number (`404`: no such vault, or someone's quick notes). Its subscribers get `vault_full` if a storage limit fills it or makes room; a drawings limit is announced to its members' apps (`vaults_changed`) |
| `GET /admin/stats` | `read`: the server's `version` (as in `GET /info`), counts of users, agents, vaults, objects, updates, snapshots, attachments and public links, `accounts_not_upgraded`, `devices_not_upgraded` and `boxes_not_upgraded` (accounts and active devices without their post-quantum keys yet, keys still sealed with X25519 alone, §4.1), and the instance's storage (`storage_bytes`: the database's pages in use plus the attachments in the file store) |
| `GET /admin/public/{id}` | `read`: a public link (§5.7) someone reported, by the id in its address — the apps take it from the link and send only that, never the part after `#`: `AdminPublicLink {id, vault_id, object_id, owner_id, owner_name, created_by, created_at, updated_at?, size}` (`size`: its copy's and files'). Never its content: the server can't read it. `404` for none |
| `DELETE /admin/public/{id}` | `accounts`: take it down — deleted as when its owner turns it off, recorded in the vault's activity log (`public_link_taken_down`, for its owners and admins) and announced to its members (`public_changed`). Their apps say an administrator took it down; making it public again makes a new link |
| `GET /admin/settings` | `read`: `{settings, read_only?, storage_bytes, storage_full}`: the instance settings below, whether (and why) the server refuses changes now, the database's size, and whether it reached `max_storage_mb` |
| `PATCH /admin/settings {…}` | `settings`: change any of the settings; the rest stay. Answers like `GET`. Takes effect at once (no restart) and is kept in the database |
| `GET /admin/clients` | the admin clients: `id`, `name`, `scopes`, `created_at`, `managed`, `tokens` (`id`, `hint` — the last characters —, `created_at`, `last_used_at`; never the tokens) |
| `POST /admin/clients {name, scopes}` | `clients`: a new client (name: 1–64 of `a-z 0-9 . _ -`, unique, else `409`) and its first token: `CreatedAdminToken {client, token}`, the only time the token is shown |
| `PATCH /admin/clients/{id} {scopes?}` | `clients`: change its scopes |
| `DELETE /admin/clients/{id}` | `clients`: delete it and its tokens |
| `POST /admin/clients/{id}/tokens` | `clients`: another token (`CreatedAdminToken`) — rotate by adding one, then revoking the old |
| `DELETE /admin/clients/{id}/tokens/{token_id}` | `clients`: revoke a token |

Managing an admin client also takes every
scope it has, and no one gives scopes they don't have themselves, so
delegating never grants more. Admin clients are also made from the server's
command line (`notekpr-server admin-client create` / `ensure`,
[operations.md](operations.md#admin-clients-scripts-and-services));
`managed` ones are kept by `ensure`, which puts back their scopes and tokens
whenever it runs.

**Instance settings** (`InstanceSettings`). A limit is a number or
`"unlimited"` (the default), and `0` means none at all; the rest are whole
numbers. A stored or older server's document lacking a setting means its
default. A change that leaves a setting below its minimum is refused (`400`)
and nothing of it is kept:

| Setting | Meaning |
|---|---|
| `max_users` | accounts of people that aren't disabled; a new person's first sign-in (or enabling an account) beyond it is refused |
| `max_agents` | agents on the server |
| `max_vaults` | vaults on the server (quick notes don't count) |
| `vaults_per_user` | vaults a person may own unless they have their own `vault_allowance`; vaults shared with them and their quick notes don't count |
| `agents_per_user` | agents a person may have unless they have their own `agent_allowance` (default 50) |
| `quick_notes_per_user` | quick notes a person may keep unless they have their own `quick_note_allowance` (default 20, §5.3); a change is announced to everyone's apps (`vaults_changed`) |
| `drawings_per_vault` | drawings a vault may hold, whoever makes them, unless it has its own `drawing_allowance` (default unlimited, §5.5); a change is announced to the apps of every vault's members (`vaults_changed`) |
| `read_only` | `true`: the server refuses changes (below) |
| `max_storage_mb` | the instance's storage: at this database size (MiB, pages in use) every vault is full (below) until it is below it again — something was deleted for good, or the limit was raised. Measured every 10 s and after every settings change. The room a family or a team gets on its own instance |
| `storage_per_vault_mb` | at this size (MiB) a vault takes no new content, unless it has its own `storage_allowance` (below); not quick notes |
| `quick_notes_storage_mb` | at this size (MiB) someone's Personal storage (quick notes, saved shapes) takes no new content, unless the person has their own `quick_notes_storage_allowance` |
| `oldest_app_version` | the oldest version of the apps the server accepts (`"0.6.0"`), above its build's (`build_oldest_app_version` in `GET /admin/settings`); `""`: only the build's (§11) |
| `max_attachment_mb` | the largest attachment, in MiB (default 25, at least 1); `GET /info`'s `max_attachment_bytes` |
| `max_update_kb` | the largest encrypted update, in KiB (default 2048, at least 8); `GET /info`'s `max_update_bytes`. Clients re-read it when a push is refused as `too_large` |
| `max_snapshot_kb` | the largest snapshot, in KiB; `0` (the default): 16 × the update size, at least 32 MiB; never below the update size. `GET /info`'s `max_snapshot_bytes` |
| `snapshot_retention` | versions (snapshots) kept per note (default 100, at least 2), applied at its next snapshot |
| `snapshot_cooldown_secs` | seconds between two snapshots of a note by one person (default 30; `0`: none) |
| `purge_undo_days` | days during which deleting for good can be undone (default 30; `0`: at once); `GET /info`'s `purge_undo_days`. A shorter period applies to what was deleted already |
| `keep_deleted_files_days` | days the file store keeps a file the database let go of (default 14) |
| `rate_limit_rps` | API requests per second per client address, bursts of 4 × (default 50, at least 1); a change starts every address afresh. IPv6 addresses count by their /64 network |
| `auth_rate_limit_per_min` | sign-in and token requests per minute per client address (default 30, at least 1); looking up and deciding on device codes, and agents' tokens, per person too |
| `person_rate_limit_rps` | requests per second per person — an account with its agents, from every address — unless they have their own `rate_allowance` (default 50, bursts of 4 ×, at least 1; below) |
| `writes_per_day_mb` | MiB of changes a person (with their agents) may send in a day, unless they have their own `write_allowance` (default unlimited; below) |
| `auto_suspend_minutes` | how long the server suspends someone whose apps keep sending requests their limits refuse, not waiting as told (default 60; `0`: it never does; below) |
| `public_notes` | `true` (the default): owners can make notes public (§5.7); `false`: no new public links, no new copies, and every link answers `404`. The links are kept; once it is `true` again each shows nothing until its maker's apps put up a new copy |
| `user_directory` | whom `GET /users/search` suggests when sharing: `"private"` (the default) people the caller already shares a vault or a note with; `"search"`, for families and companies: anyone, by display-name prefix or exact e-mail (and they can be looked up, `GET /users/{id}`). The stored `"exact_email"` of older releases reads as `"private"` |
| `invitations_pending` | invitations a person may have waiting for an answer at once (default 50, §5.6) |
| `invitations_per_day` | invitations a person may send in a day, cancelled ones too (default 50) |
| `invitation_days` | days an invitation waits to be answered — and, once accepted, for an owner's app to add them (default 14, 1 to 90) |
| `account_page_url` | where people manage their account outside the apps — a hosted service's account page, the identity provider's own (password, two-factor) —: the apps link to it from the menu under one's name and from Settings → Account, and `notekpr status` shows it (`GET /info`'s `account_page`). An `http` or `https` address with a plain host and no user part (`400` otherwise); `""` (the default): none |
| `account_page_label` | what that link says, at most 60 characters on one line; `""` (the default): `Account at <host>`. The apps show its address too when the text doesn't |
| `session_ttl_days` | how long a browser session lasts (default 30, at least 1), from the next sign-in |
| `device_session_ttl_days` | how long a session made by device code (the CLI) lasts (default 180, at least 1) |
| `agent_token_ttl_secs` | how long an agent's access token lasts (default 3600, at least 60) |

Limits are checked when something new would be created, in the transaction
that creates it; lowering one takes nothing away.

**Read-only**: everything that changes something is refused with `503
read_only` — pushes (REST and WebSocket), snapshots, attachments, keys,
vaults, members, shares, agents. What keeps working: reading and syncing
down, signing in and out (but no new accounts), devices (register, approve,
rename, remove), revoking sessions and agents, turning a public link off
(§5.7), account key and recovery setup, preferences, and administration
(which switches it off). It is
separate from a full server (`max_storage_mb`): switching it off leaves the
vaults full.

**Storage per vault.** The server counts what each vault's encrypted
content takes: the payloads of its log, its snapshots (history), its
files and its public notes' copies and their files (§5.7) — not what was deleted for good, which it keeps for the undo period
but which no longer counts, so emptying the trash makes room at once. At its
limit (its own `storage_allowance`, else `storage_per_vault_mb`) a vault is
full: new content is refused with `507 vault_full` — pushes (REST and
WebSocket), snapshots, files, undoing a deletion. Everything else goes on:
reading, members, keys (rotating re-encrypts notes into new snapshots, which
may go past the limit), renaming, deleting for good. The check runs in the
writing transaction, so a vault goes past its limit by one write at most.
It is per vault, not per person, so a full personal vault doesn't stop
someone's team vaults; with `vaults_per_user`, a person's total stays
bounded. Someone's quick notes count the same way, against a limit of
their own like how many they may keep: the person's
`quick_notes_storage_allowance`, else `quick_notes_storage_mb` — how many
they may keep doesn't bound their size, since a quick note can link any
number of files; the saved shapes in their Personal storage count too.
Subscribers —
members, and people a single note of it is shared with, whose edits are
refused too — get `vault_full` (§7) whenever it turns
full or has room again, also when an administrator changes a limit.

The server's storage limit (`max_storage_mb`) works the same way for every
vault at once: while the database is at it, every vault is full
(`vault_full` with `server: true`), whatever its own limit; deleting for
good and the rest go on. (Older servers turned read-only instead, which
also refused deleting.)

**Limits per person.** On a server many people share, limits per client
address aren't enough: one person can come from many. So each person — an
account together with its agents, which can't add to it — also has:

* **A request rate**: their `rate_allowance`, else `person_rate_limit_rps`,
  per second with bursts of 4 ×, over every authenticated request (REST,
  administration by people with the admin role too) and every WebSocket
  push. Beyond it: `429 rate_limited` with `Retry-After`, before anything
  is done. Admin clients and requests without a session count only per
  address.
* **A daily write allowance**: their `write_allowance`, else
  `writes_per_day_mb`, in MiB. Every change they or their agents send
  counts what it sends — the request body (its `Content-Length`; one
  without counts as the largest the server takes), or the message of a
  WebSocket push —, at least 1 KiB each, whether or not it is stored: a
  change is a `POST`, `PUT` or `PATCH` that read-only mode refuses (below),
  so updates, revisions, files, keys, membership-log entries, vaults,
  shares and invitations; not signing in or out, devices, the account's
  keys and settings, or deleting anything. Notes travel as base64, so they
  count about 4/3 of their size. It refills evenly over 24 hours, so a full
  allowance can be used at once and is back a day later; a new one applies
  at once to what was used (more room now, or less). A change is
  counted before it is handled, and accepted while any allowance is left
  (the last one may go past it, by its own size at most); beyond it: `429
  write_limit` with `Retry-After` (when some is back), nothing done. It
  closes what limits on storage leave open: what is deleted for good stops
  counting at once, but the server keeps it for `purge_undo_days`, so
  filling a vault, emptying its trash and filling it again would otherwise
  grow the server without bound; and things that count toward no limit
  (rotating a vault's key adds envelopes; the membership log only grows)
  can't be repeated without end either.
* **Suspension**: a suspended account (and its agents) is refused every
  request with `429 suspended` and `Retry-After` until it ends — signing in
  still works, nothing after it does —, and its WebSocket connections end
  (§7). Administrators suspend and lift (`suspended_until`, above; not
  themselves). Unless `auto_suspend_minutes` is `0`, the server suspends
  someone for that long when one of their sessions — a device, a browser,
  an agent — keeps sending requests the limits per person refuse, as a
  script that doesn't wait as told does: each refusal on a session (by the
  request rate, over REST; by any of the WebSocket's budgets for pushes and
  (un)subscriptions, of the connection or the person) adds one to that
  session's count — on the WebSocket, that connection's: a browser's tabs
  share a session —, which drains by 20 per second; at 12 000 (ten minutes
  of 20 a second) the person is suspended. Apps that wait as `Retry-After`
  says are refused at most once a second for each request they have going
  at once, far below it, however low their rate; a script sending 100
  requests a second past its rate gets there in two and a half minutes.
  Refusals while suspended, by the daily write allowance, or of awareness
  (which is only dropped) don't count. Each suspension, and each lifting,
  is in the person's audit log (`GET /me/audit`: `account.suspended` with
  until when, by the server or by whom; `account.unsuspended`).

The request rate, the write allowance and the counts are kept in memory: a
restart starts everyone afresh. A suspension is kept in the database. `GET
/admin/users` shows each person's refusals of the last 24 hours (in memory
too) and their suspension, and `limited=true` lists only those refused or
suspended in that time, the most refused first, so administrators can see
who runs into the limits and give them more room, less, or suspend them.

Apps older than 0.21.0 don't know `write_limit` or `suspended`: they would
keep refused changes but send them only once they reconnect or are
restarted, and a suspended one would keep reconnecting. Servers from 0.22.0
on accept apps from 0.21.0 on (§11), so older ones are told to update
instead.

## 10. Operations endpoints

`/healthz` (liveness), `/readyz` (database reachable, else `503`; also
`503` once the server hands over to its next version), `/metrics`
(Prometheus; optional bearer token) live at the root, not under `/api/v1`.
`/metrics` answers `404` when metrics are turned off and `401` without the
right token. All responses carry a strict CSP and security headers.

## 11. Older apps

Installed apps keep running for months, so servers and newer apps send them
values of fixed lists they don't know yet. Apps keep such a value and give
it the least it could mean, rather than fail on the message that carries it:

* **Roles** (§5): kept as written — the membership log signs a role's name
  (its bytes), so entries naming one still verify (§5.2) — and allowed
  nothing an app would have to allow: not writing, the vault's tasks or
  managing it (as `viewer`; the server enforces what the role really may).
  Content signed by someone whose roles were all unknown is refused, as a
  viewer's would be.
* **Read-only reasons** (`mode`, `GET /info`, §9): an unknown one is
  read-only all the same ("the server is read-only for now").
* **Events** (`vault_event`, `object_event`, `user_event`, §7): an unknown
  kind makes an app reload what it could be about — the vault (its
  information, keys and membership log), the note's keys, or the person's
  lists (vaults, shared notes, devices, invitations).
* **WebSocket messages** of a `type` an app doesn't know are skipped.
* **Vault kinds** (`kind` in `GET /vaults`, §5): a vault of a kind an app
  doesn't know isn't shown (the server refuses to make one, `400`). Apps
  from before this rule can't read a vault list holding a kind they don't
  know, and need updating once a new kind exists (*Apps too old for the
  server*, below).
* **Items in the vault index** (`kind`: `note`, `attachment`, `folder`): an
  unknown kind isn't shown, but its folder holds it — it moves when the
  folder is renamed or moved and goes to the trash with it (in the CRDT,
  nothing of it is lost). A folder holding one isn't moved to another vault
  (the app couldn't copy it): the app says to update.
* **Comment records** (§6.1) of an unknown `kind`: kept in the local copy as
  signed, so the app reads them once it knows them, and change nothing in
  the threads meanwhile.
* **Membership log entries** (§5.2) of an unknown `kind` can't be verified
  (what is signed depends on their fields), so the log stops being
  trustworthy there: the app doesn't open the vault and says to update —
  plainly, not as a security warning — and keeps its local copy. Servers
  refuse kinds they don't know (`400`), and serve stored entries as written
  (`GET /vaults/{v}/log`), so a server taken back to an older release
  passes on what a newer one stored.

**Apps too old for the server.** Each server build accepts apps from some
version on (`OLDEST_APP_VERSION` in `crates/server/src/apps.rs`, raised by
the release that stops working with older ones); administrators can raise
it (`oldest_app_version`, §9). An app that says it is older (`Notekpr-App`,
or `app` in the WebSocket's `auth`) is refused everything but `GET /info`
with `426 update_required` and the version it needs (`oldest_version`) —
on the WebSocket, an `error` with that code, then the socket closes.
Development builds (`dev`, a bare commit hash) and requests without the
header aren't refused; a build a few commits after a release
(`0.6.0-3-gabc1234`) counts as that release — except on a server that isn't
a release either and was built after the same release or an earlier one (or
is a development build): the version it needs is then one still to come,
which both are on their way to, so a server built from `main` takes the
apps built beside it. Apps say so plainly and keep
their unsent changes: the CLI stops syncing (its local copies keep them),
the web app stops syncing, stores them in the browser and asks for a
reload, after which it sends them (in the desktop app, whose files are its
own: to install the new version). The desktop app also compares its own
version with `GET /info`'s, to say when the server runs a newer release
(docs/desktop.md "Update it"); it never updates itself.
