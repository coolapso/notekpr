# Security model and threat analysis

Found a way around what this page promises? Please report it privately, not
in an issue or a discussion: [SECURITY.md](../SECURITY.md).

## Goals

1. Only members of a vault can read its content — not the server operator,
   not the identity provider, not other users of the same server. People a
   single note is shared with can read that note and nothing else.
2. Only the people who may write a vault (owner, admins, editors) can change
   it, and only its owner and admins delete anything for good; changes are
   attributable.
3. Losing a device must not mean losing notes; losing *all* devices is
   recoverable with the recovery key, and only with it.
4. No edit is silently lost because of concurrency, offline work or a
   misbehaving client.

## What is protected, and from whom

| Asset | Protected by | Server can see |
|---|---|---|
| Note text, titles, file and folder names, icons (emojis and pictures) and order, tags, links | XChaCha20-Poly1305 with per-vault keys, client-side | no; the update giving a note or folder a picture is a few KiB larger than one giving it an emoji |
| Attachments (bytes, names, types) | same | size, uploader and upload time |
| Vault names, descriptions, icons and pictures | same (`encrypted_meta`) | no; the size of `encrypted_meta` roughly shows whether a vault has a picture |
| Revision history | encrypted snapshots | count, size, time, author |
| Comments (text, quotes, what they are about, replies, whom they @mention) | encrypted with the note's key; each signed by its author | that a note has comments, and the number, sizes, times and authors of the records; each vault's *viewers can comment* setting. Not who is mentioned: people's own devices find their mentions |
| Presence (which note, cursor; on a drawing the pointer, what is selected, the laser) | encrypted awareness messages | that a user is connected to a vault; on individually shared notes also which of them someone has open, and when (clients announce themselves on the note too, under its id); while someone moves their pointer on a drawing, that they do (messages come up to 20 a second) |
| Favorites, recent notes, key pins, where each vault's membership log stood when last verified, synced settings (note widths, which mentions were read, the emojis and pictures last picked as icons) | account-key encryption | no |
| Quick notes (text, names, attachments) | a vault of their own, encrypted like any other | which vault holds someone's quick notes, how many notes are in it, and — from a new note in a vault at about the time one leaves the quick notes — roughly when one moved where |
| Drawings (what they show, their names, their pictures) | encrypted like notes, in their vault | which objects are drawings — never what they show or what they're called —, so how many each vault holds (it counts them against the vault's limit) |
| A person's saved shapes (kept to drop into drawings) | in their Personal storage's encrypted index (their quick notes' vault) | that it changed (the size and time of the index update), never what it holds |
| Public notes (a note's copy for its public link: name, icon, text, the files it shows) | encrypted under the link's own read key, which only the link holds (after its `#`, which browsers never send); signed with the link's own key, which only whoever made the link holds (sealed under their account key) | which notes are public, who made them so and when; each copy's size and when it changed; how many files it has and their sizes (which may tell which of the vault's attachments they are); when someone reads it, and the reader's address (in memory only, for limits). Never what it says — unless the link reaches whoever runs the server: anyone with it can read it, that's what public means |
| Vault keys | HPKE to each member's account key: to its post-quantum KEM key (ML-KEM-1024 + P-384) once they have one and the sealing app has seen it, X25519 before | no; it learns which kind of box each is |
| Document keys (every note has its own) | wrapped under the vault key for members, HPKE to each person a note is shared with (as vault keys) | no; it learns which notes are shared, with whom, and when sharing started |
| Account secrets | HPKE to each device (to its own KEM key once it has one, X25519 before), and under the recovery key (symmetric, XChaCha20-Poly1305) | no |
| Identities, memberships, roles, devices, sessions | server-enforced authorization | yes (needed to operate), and whether each account and device has post-quantum keys yet |
| Invitations (who invites whom, to which vault or note, as what) | signed by the inviting owner and, on accepting, by the person invited | yes, and the address of someone invited by it until the invitation ends — also one that has no account here (below). Never the vault's or the note's name |
| Who has an account | invitations by address answer the same whether it has one or not; the apps suggest only people one already shares with | yes (it's the server's) — but not to other people, unless its administrator makes the directory searchable |

**Metadata the server necessarily learns:** user accounts (display name,
e-mail from the IdP, OIDC issuer and subject), which users share which vault and
with what role, how many objects a vault contains, sizes and timestamps of
ciphertexts, which user and device wrote each update, and when people use it.
This is the minimum needed to authenticate, authorize, route and store data;
it is documented here so operators and users can judge it. It also sees each
connection's IP address, as any server does, but never logs it, and stores
one only while a device sign-in code waits for approval (below); and which
app and release each request comes from (`web/0.3.0`, `cli/0.3.0`), which it
neither logs nor stores.

### Where the metadata is, and who can see it

"The server sees" means: whoever can read the server's database file
(`notekpr.db`) or a backup of it — the operator, a hosting provider, anyone
with the disk. It is an ordinary SQLite file, readable with any SQLite tool.
Nothing in the app or the logs shows it:

* **Administrators** (Settings → Administration, and admin clients over
  `/admin/*`) see each account's name, e-mail, kind (person or agent),
  role, whether it is disabled, when it was created and last signed in, how
  many vaults it is in and owns, how many devices, agents and quick notes it
  has, what the vaults it owns and its Personal storage take, its own
  limits, until when it is suspended, and how many of its requests the
  limits per person refused in the last 24 hours (protocol §9) — which
  shows that someone is very busy, not what they do —, whether it has
  post-quantum keys yet and how many of its devices, and of the keys handed
  to it, don't (which shows when its apps first opened after an update);
  each vault's id, owner, size, storage limit and how many drawings it
  holds and may hold (to give one more room;
  members read the id in its settings); plus
  totals for the instance (accounts, vaults, objects, updates, storage, and
  the accounts, devices and keys not upgraded yet), the
  server's version and the instance settings. Not a vault's name, not who
  is in which vault, not who shares with whom, not activity — and never
  content.
* **Logs** have one line per request — method, path with ids replaced by
  `:id`, status, duration — plus start-up and shut-down events. No user or
  vault ids, IP addresses, tokens, query strings, bodies or names.

What the database holds, besides ciphertext and public keys:

| Table | What it tells |
|---|---|
| `users`, `identities` | accounts: display name, e-mail, OIDC issuer and subject, administrator, disabled, created and last sign-in; an agent's owner; a person's own limits (vaults, agents, quick notes, the storage of their Personal storage, requests per second, writes per day) and until when they are suspended |
| `devices`, `sessions`, `agent_credentials` | each account's devices and their names (the browser and system, or `notekpr CLI on <host name>`), sessions, and when each was created, last used (to the minute; only the latest time is kept), revoked |
| `vaults`, `vault_members`, `member_log` | who owns each vault, who is in it with which role, who added them and when; which vault is someone's quick notes (their Personal storage); how much its content takes, and its own storage and drawings limits; the membership log's entries (user ids, roles, public keys, key commitments, times) |
| `objects`, `updates`, `snapshots` | how many notes and other objects a vault has, which of them are drawings (said by the app that made each, never changed), when each was created and changed, and for every change (notes, drawings, the file tree, comments): who wrote it, from which device, when, and its size. Comment threads are objects named after their note (`c_<note id>`), so it also tells which notes have comments. When a note was deleted for good, and whether that was undone |
| `attachments`, `file_deletions` | each attachment's size, who uploaded it, when; when it was deleted for good; the name of its file in the file store (vault and attachment ids and a random part); files to delete from the store, and since when |
| `device_grants` | device sign-ins waiting for approval: the client's name, when it asked, and the address it asked from — the address only until the code is approved, denied or expires (it is shown to whoever approves the code, so one asked for by someone else stands out) |
| `object_shares`, `object_keys` | which notes are shared individually, with whom, with which role, by whom and since when |
| `public_links`, `public_files`, `public_links_gone` | which notes are public (their public links' ids and public keys), who made each and when, when its copy last changed, the sizes of the copy and its files; the ids of links turned off or taken down |
| `invitations` | who invited whom (an account, or an e-mail address as typed, which may have no account here) to which vault or note, as what, when, until when; whether they accepted (declined ones look unanswered), and both signatures. An address is kept only until the invitation ends (done, cancelled, expired — `invitation_days`, default 14 — or its inviter stopped being an owner); an ended one is deleted a day after it was sent |
| `user_prefs` | when someone's encrypted preferences last changed, and their size |
| `instance_settings` | the instance's limits and read-only switch, and when they last changed |
| `audit_log` | account, device, membership, sharing and key events: who did what to whom, when (ids, roles and device names; never names of notes or vaults); suspensions, by the server or an administrator, and until when |

Kept only in memory, never written: IP addresses (used for rate limits;
except a device sign-in code's, above), who is connected right now,
presence (which vault — and, for individually shared notes, which note —
someone has open), and for the limits per person how much each person
requested and wrote lately (as the state of their budgets, not a log) and
how many of their requests were refused in the last 24 hours.

A vault's size (`vaults.storage_bytes`) is the sum of sizes the server
stores anyway — ciphertexts of its log, history and files — kept current as
they change, to hold each vault to its storage limit. Its members see it in
the vault's settings. People a single note is shared with learn only
whether the note's vault is full: their edits wait while it is.

Deleting something for good (emptying the trash) takes it away from everyone
at once, but the server keeps its ciphertext for `purge_undo_days` (an
instance setting, default 30; 0 deletes at once), so that the vault's
owner and admins can undo it; then it is deleted. Database backups keep it for as long as they
are kept.

**Attachments in a file store** (a folder, or S3-compatible storage run by
the operator or a provider: `--file-store`) are the same ciphertext the
database would hold, under names made of the vault's and the attachment's
random ids. Whoever runs the store learns their sizes, when they were
written and read, and how many a vault has — what the server's operator
knows anyway — never names, types or content. Files are served through the
server only (no links to the bucket), so the store never sees who reads
them. Its credentials come from the server's environment and are never
logged. A file stays in the store for `keep_deleted_files_days` (an
instance setting, default 14) after the database let go of it, so restoring a recent backup finds it,
and for as long as the store's own backups or versions keep it.

Deleting one's account (Settings → Account, `notekpr delete-account`)
deletes at once what is the person's: the vaults they own with everything
in them, their Personal storage (quick notes, saved shapes), agents, devices, sessions, keys, sign-in
identities and preferences. What stays is in vaults that aren't theirs:
what they wrote there (encrypted, with their user id as its author) and
their user id in membership logs and audit entries — not their name or
keys. Backups keep the rest for as long as they are kept.

### A server many people share

On a server of one's own, whoever runs it is oneself, someone in the family
or the company's IT. On a server many people share — a hosted service, such
as notekpr's own — it is someone else, for everyone on it:

* **Whoever runs it** sees what any server sees (above), for every account:
  who has one, the name and address each signed in with, who shares with
  whom, how much each vault takes, when people write and from which device.
  Never content, nor the names of notes or vaults, nor anything else that
  is encrypted. Asked for an account's data — by a court, say — that
  metadata and ciphertext are all it has to give. It can limit, suspend,
  disable or delete an account; it can't read one.
* **The other people on it** see nothing of you unless you share with each
  other. The apps suggest only people one already shares with (the
  `private` directory, the default, which such a server should keep);
  inviting an address answers the same whether it has an account or not;
  accounts can't be looked up. Anyone may invite you, though: an invitation
  to a vault shows you its sender's name and address, and they learn yours
  only if you accept. People you share a vault with see your name, address
  and public key; people you share only a note with, your name and key.
* **Abuse**, without reading anything: limits per person (protocol §9)
  keep one account — from however many addresses, with its agents — from
  slowing the server down or filling it for everyone: a request rate, a
  daily write allowance, storage per vault and for Personal storage, and
  how many vaults, agents and invitations a person may have. Someone whose
  apps keep hammering far past their rate is suspended for a while (unless
  the operator turned that off), and administrators see who runs into the
  limits — how often, never what for — and can give them more room or
  less, suspend or disable them. The counts are kept in memory only; a
  suspension is kept in the database and in the person's own audit log,
  and their apps say until when.
* **Public links** let anyone with an account put content anyone can read
  — and the server's operator can't, unless they have the link. Someone
  who reports one gives its link to an administrator, who can read it with
  the link and take it down: the apps send the server only its id
  (protocol.md §9). The administrator sees whose it is, and can suspend or
  disable that account. An instance can also turn public notes off
  (`public_notes`): every link then stops working until they're on again. Limits per address count an IPv6 address
  by its /64 network, which is what one connection usually gets.

## Cryptography

All primitives come from maintained, widely used Rust crates (RustCrypto
`chacha20poly1305`, `hkdf`, `sha2`, `ml-dsa`; `hpke`; `ed25519-dalek`; `blake3`). No custom
primitives. Formats:

* **Content**: `version ‖ epoch ‖ 24-byte random nonce ‖ ciphertext ‖ tag`.
  Subkey = HKDF-SHA256(vault key of that epoch, purpose label). AAD binds the
  purpose, header, vault id and object id, so ciphertexts cannot be swapped
  between objects, vaults, purposes (e.g. replaying a snapshot as an update) or
  epochs.
* **Key wrapping**: HPKE base mode (RFC 9180) DHKEM(X25519, HKDF-SHA256),
  HKDF-SHA256, ChaCha20-Poly1305. `info` separates use cases; AAD binds vault id,
  epoch and recipient (or user and device id). A second version of the box
  uses the hybrid KEM `MLKEM1024-P384` (ML-KEM-1024 with P-384,
  draft-ietf-hpke-pq), which holds as long as either half does; the version
  byte names the suite.
* **Signatures**: Ed25519 with strict verification over length-prefixed,
  domain-separated statements (account key self-signature, device approval,
  recovery-key rotation). Accounts also have an ML-DSA-87 key, which with
  the Ed25519 key signs the account's KEM key. Where a signature decides
  who gets a key — the membership log, note-key grants, invitations and
  their acceptances — it is hybrid once the
  verifier knows the signer's ML-DSA key: ML-DSA-87 over the same statement
  beside the Ed25519 signature, and it counts only if both verify
  (protocol.md §4.1). Device approvals and recovery-key rotations, which
  only the server checks, carry the second half too once the server has
  the account's post-quantum keys; it checks any that comes.
* **Recovery key**: 256 random bits plus a 16-bit checksum (typo detection),
  base32. No password-derived keys exist anywhere, so there is nothing to
  brute-force offline.
* **Fingerprints**: 128-bit BLAKE3 hash of an account's X25519 and Ed25519
  keys, shown for out-of-band comparison (not of its post-quantum keys,
  which the Ed25519 key signs and apps pin on first sight); device
  verification codes are 60 bits and cover a device's KEM key too.
* **Transport**: TLS terminates at the reverse proxy (HSTS is set when the
  public URL is https). All application-level protections above hold even
  without TLS, but sessions and metadata need it.

## Threats

### Compromised or malicious server (or its backups)

* **Reads content?** No — it never has a key. Backups contain only ciphertext.
* **Substitutes a public key to receive a vault key?** Mitigated: clients verify
  self-signatures, pin keys on first use and refuse (with a clear warning) if a
  pinned key changes; fingerprints can be compared out of band. Residual risk:
  a server that substitutes keys *before* the first share between two people is
  only detected by comparing fingerprints.
* **Keeps a copy to open once X25519 is broken?** Keys handed to people
  and devices are sealed with a hybrid of ML-KEM-1024 and P-384, which
  holds as long as either does, once their apps have post-quantum keys:
  apps from 1.2.0 on move to them by themselves, and seal to the
  post-quantum keys of whoever has them; once an app has seen someone's, a
  server that hides them is refused. Content is under 256-bit symmetric
  keys. Not covered:
  copies taken before an upgrade (backups among them) keep the boxes sealed
  with X25519, and those also open what's written later (a device's box
  holds the account secret the new keys come from, and vault keys stay in
  use); a device that never opens notekpr again keeps such a box of the
  whole account secret (the devices list marks it *not upgraded*: remove
  it), and someone who never comes back keeps theirs. A server that hides
  someone's post-quantum keys from an app that hasn't seen them yet gets
  it to seal to them with X25519 alone (residual risk 5).
* **Adds a member on its own, or changes someone's role?** Every membership
  and key change is an entry in the vault's owner-signed, hash-chained
  membership log (protocol.md §5.2). Each entry must be signed by someone who
  is an owner at that point, checked from the vault's creator's key — the
  first entry's signer, pinned like any key — so the log still verifies after
  they leave. Owners are equal: whoever is made one can do all an owner does,
  remove the others included, so it is a role for people one trusts with the
  vault; the server can't make anyone an owner, only owners can. Owners'
  clients give vault keys only
  to members the verified log lists with that role and key, and a note's
  keys only to people the log has it shared with, members see
  anyone the log doesn't list flagged in the member list, and rotation stops
  with a security warning if the server lists an unknown member with keys.
  A role from a newer release that an older app doesn't know is kept as
  signed and allowed nothing beyond reading (protocol.md §11), so it can't
  make an older app accept anyone's writing. A log entry of a kind an older
  app doesn't know stops it from opening the vault (it says to update), so
  a server can't slip a change past it that way. Nor once Ed25519 can be
  forged: the log carries people's post-quantum keys (in the entries that
  add them, or written down by an owner's app, its own first), and from
  the entry that gives a signer's keys on, what they sign needs an ML-DSA-87
  signature too; an owner with keys makes owners only of members with
  keys. So once every owner of a vault has keys in its log — at once for a
  vault made from 1.3.0 on, the first time an owner opens it with an app
  from 1.3.0 on for one from before (servers from 1.3.0 refuse older apps;
  a server that lies about that can't be stopped from fooling an older
  app) — nobody can continue its log by forging Ed25519. The server runs
  the same rules before it stores an entry, so a log it stored still
  verifies; apps check the keys a log gives people against the ones they
  pinned (residual risks, 5).
* **Adds someone by inventing an invitation, or accepts one for them?**
  Sharing is by invitation (protocol.md §5.6): an owner's app adds someone
  only for an invitation signed by someone the verified log has as an owner
  now, not older than 90 days, and accepted by the account it named with a
  signature made with the very key the app then wraps the vault's (or the
  note's) key to — and pinned already, if the app pinned one for them. So
  the server can't invent an invitation, can't change its role, vault or
  note, can't move one made to an account to anyone else, and can't accept
  for someone whose key an owner's app knows. For someone no app of the
  owner's has pinned yet, a server that claims they accepted, with a key of
  its own, is first-contact key substitution (residual risks, 1), as when
  sharing directly was a click. An invitation **by address** is weaker:
  who has an address is the server's word (as it is for signing in), so a
  malicious server can show it to an account of its choosing, which then
  joins (residual risks, 8); the owner's apps say who accepted which
  address, so it shows. Nor does it learn more than before: it already
  knew who shares with whom. Apps of the person invited check the
  invitation's signature with the inviter's key, and pin that key on
  accepting. Both signatures are hybrid (#79): an owner's app requires both
  halves of the invitation where the log has the inviter's post-quantum
  keys, and of the acceptance with the person's own, which then go into the
  log — so once Ed25519 can be forged, an invitation made up in an owner's
  name, or an acceptance in someone else's, doesn't get anyone added.
* **Shares someone's Personal storage (quick notes, saved shapes)?** The
  server refuses members and note shares there, and as with every vault it
  can't add anyone on its own: their owner's apps never sign anyone into
  them. Nor can it make a vault someone else owns or shares pass for one's
  quick notes: apps take for them only a vault of that kind the person owns
  alone.
* **Says which objects are drawings, and counts them?** It has to, to hold
  each vault to a number of drawings: apps say an object is a drawing when
  they make it, and the server counts them per vault. That's all it learns
  of them — not what they show or what they're called. A lying app only
  miscounts its own vault's drawings; a lying server can refuse or allow
  drawings, as it can refuse or allow anything, but learns nothing more.
* **Hands a member a vault key it made itself** (so it could read what they
  write next)? The owner commits to every epoch's key in the log; clients
  check each key they receive against the commitment and refuse a vault
  whose key doesn't match or was never announced (epochs start at 1, so a
  key "from before" the first is never one). No key is used before
  that check: when the server won't give the log, the copy verified last
  checks the keys, or the vault waits. People a single note is
  shared with use only a note key an owner signed giving them. They don't
  see the vault's log, so the server shows them, with signed entries of it,
  that whoever signed the key is an owner, traced back to the log's first
  entry; they pin who signed that the first time (trust on first use, like
  every key). Without that proof, no key counts (an owner's app signs again
  a key given by someone no longer an owner). Which owner signed is then no
  longer the server's word, though it could still show one removed since
  (residual risks, 7). The grant is a hybrid signature where the proof
  gives the signer's post-quantum keys (always in a vault made from 1.3.0
  on), so forging Ed25519 doesn't give them a key; the keys the proof gives
  are checked against the ones their apps pinned.
* **Rolls back or rewrites the membership log?** Clients remember the last
  entry they verified; a log that no longer contains it is a security error.
  The person's synced settings carry it to their other apps, new ones too,
  so a new device can't be shown a vault as one from before the log
  either (unless the server also hands it settings older than that log,
  which a device that never saw newer ones can't tell). Vaults from before
  the log are trusted as their owner's client saw them when it signed the
  first checkpoint.
* **Enrolls a rogue device?** Requires an account signature over the device key,
  which only a holder of the account secret can produce, and the user compares
  a verification code shown on both devices.
* **Gives a new device its own account secret?** Anyone can encrypt to a
  device's public key, so the server could send a pending device a secret it
  made up, and then read what that device writes. The verification code also
  covers the account key: the new device computes it from the account key it
  expects (and pins it), the approving device from the real one, and the new
  device refuses a secret whose public key differs from the pinned one —
  also on every later unlock.
* **Tampers with, reorders or replays updates?** AEAD rejects tampering;
  object/vault/epoch binding rejects moved ciphertexts; CRDT updates are
  idempotent so replays are harmless.
* **Replays an older recovery update** (for a recovery key since replaced
  because it leaked)? The signed update covers a version that the server
  only lets go up; once a versioned update is stored, no older or
  unversioned one is accepted.
* **Hands out older preferences** (say, from before someone's key was
  pinned, so a substituted key would be trusted on "first" use)? Preferences
  carry a counter inside their encryption, and each browser keeps its own
  sealed copy of them as it uses them; an older copy from the server is not
  used (a browser that
  never saw the newer one can't tell). Nor is one of our apps saved again,
  newer by then, a way to make another forget: whatever copy comes in, an
  app keeps the pins, vault roots and log heads it has (a key accepted as
  changed on one device is asked about again on the others), and the CLI,
  which saves settings too, never saves one without those it has seen.
* **Withholds updates or rolls back state?** Clients track the highest sequence
  ever seen and warn on regression, then re-push their state (CRDT merge
  restores lost content). A server can still delay or drop *future* deliveries
  (availability is not protected).
* **Injects content as a member?** It has no vault key, so it cannot produce
  valid ciphertext. Nor can it help someone who has the key but may not
  write (a viewer, or someone removed): every update and snapshot is signed
  by its author, and clients accept content only if the vault's log lists
  that author with that key as someone who could write it. Content by an
  author a client's copy of the log doesn't know yet waits until the log is
  reloaded; it is never applied unchecked. (In vaults made before
  signatures were required from a vault's start, see
  [residual risks](#residual-risks-and-planned-hardening), 2.)
* **Reads or changes a public note?** A public link's read key is the
  part of the address after `#`, which browsers never send: the server
  stores copies it can't read, unless it comes across the link (anyone who
  has it can read the note; that's what public means). It can't change
  what a link shows either: each copy is signed with the link's own key,
  whose public half the link's id is derived from, and the page checks it
  (and the copy's files against their ids, which are their hashes) before
  showing anything. Nor can it get the note's content put under a link it
  knows: the link's keys are sealed under the account key of whoever made
  it, so it can't hand their apps keys of its own, and their apps never use
  again a link they turned off (they keep its id in their synced settings,
  and never forget one). It can show an older copy, or none (protocol.md
  §5.7). What it can hide is a link being turned off: from the maker's
  devices that haven't seen their settings since, and from all of them when
  *another* owner turned it off (residual risks, 9).
* **Learns metadata** (see above). Mitigation: minimal metadata by design.

### Stolen credentials

* **Stolen OIDC session or IdP account**: gives a *session* but no keys. The
  attacker can register a pending device, which only becomes useful if the user
  approves it after comparing codes. They could also delete or corrupt data the
  account can write; revision history and the one-generation retention of raw
  updates allow recovery, and the owner can remove the account from vaults.
* **Stolen session token** (e.g. from a compromised browser): revocable from
  Settings → Sessions or by removing the device; tokens are stored hashed on the
  server.
* **Stolen recovery key** alone: useless without signing in as the user; with
  both, the attacker can enroll a device. Users can rotate the recovery key.
* **Stolen agent secret**: revoke it in Settings → AI agents; tokens live one
  hour; the agent only ever had the vaults explicitly shared with it.
* **Stolen admin client token** (`notekpr_a_…`): gives what that client's
  scopes allow — reading accounts and their metadata above, and with more
  scopes changing limits and read-only mode, disabling accounts, the admin
  role, admin clients — and nothing in any vault. An admin client is no
  account: no route but `/admin/*` accepts its tokens, it has no keys or
  memberships, and it can't sign in to the web app or the WebSocket. Revoke
  the token (Settings → Administration → Admin clients, the API, or
  `notekpr-server admin-client`) without a restart; give each consumer its
  own client with only the scopes it needs, so one leak is one revocation.
  Tokens are stored as hashes; a client with the `clients` scope can only
  hand out scopes it has.

### Malicious collaborators

* **Strangers on a shared server** can't list who has an account, nor check
  an address: the apps suggest only people one already shares a vault or a
  note with, and an invitation by address is answered the same whether it
  has an account or not (an administrator may make the directory
  searchable by name, for a family's or a company's server). Nor can they
  put anyone anywhere: every share is an invitation the person accepts.
  Inviting is limited (per person, waiting and per day), and an invitation
  shows only who sends it (their name and, for a vault, their address) —
  never the name of what it's to.
* **Viewers** cannot write notes: the server rejects their pushes (but for
  comments), snapshots, attachment uploads and deletes. They do hold the vault
  key, but every update and snapshot is signed by its author and clients
  accept only authors the log lists as writers, so a viewer can't forge
  content even with the server's help (for what remains, see
  [residual risks](#residual-risks-and-planned-hardening), 2).
* **Comments** (by anyone who can read a note, unless the owner turns it off
  for viewers) are records that are only ever added. Each is signed by its
  author over its content, and clients count an edit only from the comment's
  author and a deletion from its author or a vault owner, so nobody can
  change or remove someone else's comment, or comment in someone else's name
  — not even with the server's help. A comment by someone whose key a reader
  doesn't know (yet) is shown marked as unverified and can't change anything.
  The server could leave out records it was sent, as it could any update.
  A comment can mention only people the writer's client offers (the vault's
  members; on a note shared with someone, its owner and its commenters);
  a crafted one naming anyone else notifies nobody who can't already read
  it, and mentions are never looked for in notes shared with someone.
* **Editors** can change content and move it to the trash, but not delete
  anything for good — the server refuses them emptying the trash, purging a
  note and deleting an attachment — nor manage members or keys. Their writes
  are attributed (author and device are recorded per update) and history
  allows restoring earlier versions. Because the server can't check what a
  snapshot contains, a malicious editor can still damage the *server's* copy
  of history (e.g. snapshots that drop content; a per-person cooldown keeps
  this slow).
  Members' local replicas, Markdown exports and server backups are the
  recovery path. Deleting for good is not theirs, and the owner and admins
  can undo it for a while (above).
* **Owners** are equal, and a vault always keeps one: the last owner can't
  leave or be demoted, and can't delete their account while other people are
  in the vault — they make someone else an owner, or delete it, first. A
  vault with one owner depends on that person's account: if they lose every
  device and their recovery key, nobody can change its members or keys any
  more (its members still read and write it, and can export it). The apps
  suggest a second owner for a vault others use; hiding that hint asks to
  acknowledge this first.
* **Admins** are editors the owner trusts with the vault's tasks: emptying
  the trash (deleting for good, recorded in the vault's activity log, and
  undoing that while the server keeps it) and reading that log. They don't manage members, keys or the vault's settings.
  Their role is in the owner-signed membership log like every other, so a
  server can't present someone as an admin the owner didn't make — though,
  holding the data, it could delete it without anyone's help. Agents can't
  be admins.
* **Removed members** lose server access immediately and the vault key is
  rotated in the same request, so content written afterwards is unreadable
  to them even if they obtain ciphertext: the server refuses a removal
  without the new key, and stores both or neither. Data they downloaded
  before removal cannot be revoked — the UI says so. Every note's document
  key is renewed with it (members could unwrap them all) — also the keys of
  notes deleted for good that can still be undone, so undoing it brings back
  no key they knew.
* **People who leave on their own** (or an agent that is deleted) can't renew
  the key: only an owner can. The server marks it, and the owners' apps
  rotate it the next time they're online (protocol.md §5.4). Until then new
  content is written under a key the person still knows; they could read it
  only if the server — or a leak of its data — handed them the ciphertext.
  Writes aren't held back meanwhile, so a vault stays usable while its
  owner is away. The same goes for someone removing a note shared with them
  from their list, and for a shared note deleted for good and brought back.
* **Recipients of a single note** hold only that note's document keys from
  the moment sharing started. Sharing gives the note a fresh key that has no
  chain link to its earlier ones, so even with all the ciphertext a recipient
  cannot decrypt the note's history from before it was shared; the server
  also hands out only content from that epoch on (`share_from`). Nor do they
  get the vault index (paths, other titles), other notes, attachments, the
  member list (but for what follows) or the vault key. They learn who owns
  the vault: the log entries showing that whoever signed their note's key
  is an owner, from the log's first entry, which names who made the vault.
  In a vault older than the log, that first entry is the checkpoint its
  owner signed when the log started: it lists everyone who was a member
  then, and is shown whole, as it is signed whole. They see the presence
  of people working on that note. Nor do they see the vault's sequence numbers, which
  would tell them how much happens in the rest of the vault: they count in
  the note's own positions (its updates and comments, one by one), from
  where sharing last started, so they don't learn how much the note changed
  before either (protocol.md §5.1, *Positions*). What they do learn is what
  they read: when the note and its comments change, and the user ids of
  whoever wrote them or stored its revisions (members' apps store those of
  every note now and then) — whose names and keys they may look up, as
  those of the vault's owners and of whoever shared the note with them;
  nobody else of the vault's. Of its comments they get those written since it was
  shared, and earlier ones only if the sharer chose to include them (then
  everyone the note is shared with gets them). They cannot share it further or change its key. When
  the owner removes one, the note's new key comes in the same request; as
  with vault members, what they already downloaded stays with them. Images embedded from
  vault attachments are not shown to them (the attachments aren't shared).

* **Public links** (protocol.md §5.7) are made and turned off by owners
  only, and only the apps of the owner who made a link put up its copies:
  nobody else ever holds its keys. What the page shows follows the note,
  so whoever may write the note — editors too — changes what it shows, as
  they change the note; nobody can put anything else on it. A note shared
  on its own with someone who can edit it can't be public (nor shared so
  while it is): they don't see the vault's other files, and could
  otherwise link one into the note for the owner's apps to publish.
  A note that was ever shared so, as far as the vault's membership log goes
  back, carries no files when public: links such a person left in it can't
  publish files they never had.
  Anyone who has the link can pass it on, and whoever made it keeps its
  keys, even once no longer an owner (the link then ends): with the
  server's help they could show readers a copy of their own. A copy holds
  only the note's name (not its folder), icon, text and the files it shows
  or links to — never its comments, history or other notes. Internal links
  are rewritten before it is encrypted: to a file of the copy, or to their
  text alone, so no folder or other note's name the note doesn't spell out
  in its own words is in it.

### Compromised device

A compromised, unlocked device exposes everything that device can decrypt
(this is inherent to E2EE). Mitigations: remove the device (revokes its
sessions and envelope), rotate keys of shared vaults, rotate the recovery key.

### Local storage

| Client | At rest |
|---|---|
| Browser | Device secret and the session's token (until it signs out) in `localStorage`, unsent updates (already encrypted with vault or note keys) and new notes' keys not registered yet (wrapped under the vault key) in `localStorage`, and a local copy of each vault in IndexedDB, encrypted with the vault's (or shared note's) keys like the server's copy. No plaintext notes are persisted; content is decrypted into memory. The local copy is deleted when access to a vault ends and by "Forget this browser". Protection of the browser profile relies on the OS account and full-disk encryption. |
| Browser, "Keep this browser usable offline" (opt-in) | Additionally, kept for use without the server: the session token, this device's wrapped account key, the vault list with the wrapped vault keys (only those that checked out against the vault's membership log, and that log as verified) and the encrypted preferences (`localStorage`), and a service worker with a copy of the app's own files. With the device secret next to them, a copy of the browser profile can then be decrypted **without the server — and removing the device no longer cuts it off**. Off by default; the setting explains this. Turning it off, "Forget this browser", a dead session or a device the server reports as removed delete the stored data. |
| CLI, default | Encrypted local replica (vault-key encrypted CRDT state, sealed with a local key file `0600`). The key file sits in the same profile directory, so this protects against other OS users and stray copies of single files, but not against a copy of the whole directory (a backup, a synced folder) or malware running as the same user; use full-disk encryption. Moving the key to the OS keyring is planned. |
| CLI, plaintext mirror (explicit opt-in) | Ordinary Markdown files readable by any program running as the user — the point of the mode. It must be enabled explicitly and the CLI explains the implications. A hidden `.notekpr-folder` at its top says who keeps it (a random id and a label such as "the CLI, profile 'default'"), taken under a lock on the folder as the sync starts, so two profiles or apps on one computer (releases that have it, on a disk that can lock) don't keep one folder — which would carry one server's notes to the other ([cli.md](cli.md#4-sync-and-the-markdown-mirror), "One keeper per folder"). |
| Desktop app, its window | As the browser's rows above, in the app's own webview profile (one per server it was used with, so nothing of one server's session ever goes to another), under the app's data folder ([desktop.md](desktop.md#where-it-keeps-things)), which the app makes readable by the person's account only (`0700`, as the CLI's; one that is a link elsewhere keeps the rights of where it leads); on macOS where WebKit keeps it, one data store each in `~/Library/WebKit/md.notekpr.Notekpr/`, which only the person's account can read; no service worker. |
| Desktop app, only on this computer | As the window's row above, in a webview profile of its own (`this-computer`), plus the server's data: its database and attachments under the app's data folder, the same ciphertext a server holds. With the device key in the window's storage beside them, a copy of the app's data folder opens the notes without anything else: protection relies on the OS account (the data folder `0700`, as the window's row says) and full-disk encryption. |
| Desktop app, Markdown folder (opt-in) | As the CLI's two rows above: a CLI profile of the app's own (one per account) holding this computer's device key and the account secret (unwrapped by the app from the device's envelope, never handed over by the window), sealed with a local key file `0600` beside them, and the encrypted replicas; plus the decrypted Markdown files in the folder chosen, after the person confirmed in a system dialog what that means. "Forget this computer" and *Stop* delete the profile (never the Markdown files), each after a yes in a system dialog; a device the server reports as removed stops it (what it kept stays until then); signing out drops its session token once the server says the session ended. |
| Agent gateway host | Holds the agent's keys and plaintext of the vaults shared with the agent. Treat it like any server with secrets; the gateway listens on localhost by default and requires a bearer token. |

### Untrusted sync operations

Every operation a client receives is authenticated (AEAD with its context) and
merged by the CRDT. A malformed or undecryptable update is skipped and
reported, never applied partially. Duplicate deliveries are no-ops.

### Loss of encryption keys

* One lost device: approve a new device from another one.
* All devices lost: recovery key.
* All devices *and* the recovery key lost: the notes cannot be recovered — by
  design there is no server-side master key. Export your vaults regularly.
* **No lock-in**: with the recovery key (or a device) and an encrypted export
  (`notekpr export-encrypted`, `GET /me/export`, or
  `notekpr-server export-user` from any server backup; it also lists the
  names of the people in it, which the server knows anyway, so recovered
  comments say who wrote them), everything a
  person could read decrypts offline into Markdown files with
  `notekpr recover`, without the server ([recovery.md](recovery.md)). The
  export is the server's word, so it carries each vault's membership log,
  each shared note's owner proof and the person's encrypted preferences
  (whom their apps trust), and the recovery checks it as the apps do: keys
  against the owner's commitments, content against who could write it, a
  shared note's key against the proof (and against the device's own pins
  when recovering with one). What fails is left out and listed; a vault or
  shared note that can't be checked at all (no log in the export, or one
  that doesn't match what the person's apps saw) is recovered into a folder
  marked "(unchecked)", with the reason.

### Web application threats

* **XSS**: a note is content from other people (vault members, whoever shared
  it), shown in the page that holds the decrypted keys. The reading view
  renders Markdown with only `http(s)`/`mailto`/in-vault link targets and
  escaped attributes; the editor inserts only escaped text. Raw HTML in notes
  goes through an allow list (`crates/editor/src/html.rs`): it is tokenized as
  a browser tokenizes it (html5ever) and written out again from the tokens,
  keeping formatting elements (`details`, `kbd`, `sub`, tables, …) and a few
  attributes with checked values (`align`, `colspan`, `width`, …). Scripts and
  styles with their content, frames, objects, forms, SVG, MathML, comments,
  event handlers and the `style`, `class` and `id` attributes are dropped —
  nothing a note can draw over the app (a fake "re-enter your recovery key"),
  no DOM clobbering, nothing posing as the app's own markup. The one thing
  read from them is a text or background color on a `span`, `font` or `mark`:
  it becomes the app's class for the nearest color of a fixed palette
  (`crates/editor/src/color.rs`), so no CSS from a note reaches the page.
  Nor from a table's column widths (the `<!-- widths: 120 auto -->` line
  above it): only whole numbers, clamped to a range, which the app writes
  into the page as widths in pixels; a line with anything else sets none.
  Links and images in HTML follow the Markdown rules. The editor's preview of
  an HTML block is parsed into its own element, so no stray tag reaches the
  editor's lines. Math is MathML written by math-core from the LaTeX, escaped
  by construction (text is text, colors are checked, no links); a formula
  nested deep enough to overflow the stack is refused before it is
  converted. A Mermaid diagram is SVG from merman (`crates/diagram`) at
  Mermaid's strict security level, which no diagram can loosen: labels are
  sanitized (no scripts, event handlers or frames, and no ids or `data-*`
  attributes, so nothing in a diagram passes for the app's own note links,
  tasks or comments), its style sheet only
  styles that diagram (tested), links go only to web and mail addresses, in
  a new tab, and its box contains whatever its styles do (`contain: paint`:
  a `position: fixed` label can't cover the app). It runs in a WebAssembly
  module of its own with bounded work, so a diagram that crashes it doesn't
  take the app down. A strict Content-Security-Policy (`script-src 'self'
  'wasm-unsafe-eval'`, no inline scripts or event handlers, `frame-src
  'none'`, `frame-ancestors 'none'`, `object-src 'none'`) is a second layer.
  External images are not loaded (also prevents tracking pixels), and there
  are no embeds (`iframe`, video) for the same reason: whoever writes a note
  would choose what your browser loads.
* **Public pages** (`/p/…`, protocol.md §5.7) show content by whoever
  writes a note to anyone with its link — also to people signed in to the
  same server in the same browser, who would otherwise see it only if it
  were shared with them. The page is the same app, under the same
  Content-Security-Policy, and the note goes through the same reading view
  as above — that, not anything the page leaves out, is what keeps a note
  from reaching the session and keys stored for that origin. It doesn't
  load them or connect to the server's WebSocket, and its files open as
  pictures, videos and sounds or download, never as pages. External images
  aren't loaded there either.
* **CSRF**: the API uses bearer tokens, not cookies. The OIDC login itself is
  bound to the browser that started it (an HttpOnly, SameSite cookie checked at
  the callback), so a login link prepared by someone else can't sign a victim
  into the attacker's account.
* **Open redirects**: login `return_to` must be a same-origin path.
* **Clickjacking**: `X-Frame-Options: DENY`, `frame-ancestors 'none'`.
* **Supply chain**: the browser client contains no third-party JavaScript; all
  dependencies are Rust crates pinned in `Cargo.lock`. Run `cargo audit` /
  `cargo deny` in CI (see development.md).

### The desktop app

The desktop app ([desktop.md](desktop.md)) runs the web client in the
system's webview (WebKitGTK on Linux), from files built into the app; it
never loads a page from anywhere else, and links open in the default
browser. What it adds to the above:

* **Signing in** happens in the system browser, which comes back to the
  app over loopback with a one-time code (protocol.md §3, "Apps"). The
  server sends the code only to an IP-literal loopback address the sign-in
  started with, only in the browser that started it (the login cookie),
  only after the person confirmed it on the server's page comparing a code
  with the one the app shows, and swaps it only with the PKCE verifier that
  never leaves the app's native side — a code seen in the browser's
  history, a log or by another program is useless. The confirmation is
  what stops a sign-in link someone else made (another account on the
  same computer, listening on a loopback port of its own, with its own
  verifier): signing in at the identity provider alone, even silently,
  sends nothing to anyone's app. The app's listener answers only its
  random path, on its own address (a page reaching the port under another
  name gets nothing).
* **The server's own words** in the app are few: its sign-in provider's
  name, and two links: to an account page elsewhere if its administrators
  set one, and where *Feedback* goes (notekpr's makers' page unless its
  operator says otherwise) — plain web addresses, shown with the link
  (when its text doesn't say it, beside it or on hover) and opened in the
  default browser like any other. A malicious server could send people to a page of its
  choosing that way, as it could by e-mail; it can't make the app show or
  run anything of its own.
* **Cross-origin API calls** are allowed for the app's fixed origins only
  (`tauri://localhost`, `http(s)://tauri.localhost`), without credentials:
  the API takes bearer tokens, so no web page gains anything, and other
  origins get no CORS headers (so a page can't, say, start device-code
  requests that would show the visitor's own address).
* **The window and the app's native side** talk through Tauri's IPC, and
  only the app's own window may (its capability names each command; none
  of Tauri's own or its plugins'). The commands are written for a window
  running someone else's script — the second layer behind the HTML allow
  list above: none reads or writes a file the person didn't choose in the
  system's own folder picker (the window gets a number for the folder,
  never a path to name one), runs a program other than the default browser
  for a web or mail address, or adds a server or starts a Markdown folder
  without a yes in a system dialog, which a script in the window can't
  give. Bringing notes into the Markdown folder (moving them into a
  vault's folder there, or copying them from another folder) works only
  in folders picked that way, after a yes in a system dialog that names
  the folders, the vault as the app's own sync knows it (never as the
  window names it) and how many others share it. Taking over the CLI's Markdown folder (desktop.md,
  "From the CLI") is the one thing the app does outside folders picked:
  only for a CLI profile of the account the window's device was handed
  over for (its server and the user the server confirmed), after a yes
  in a system dialog naming the folder and the profile, it stops and
  disables that profile's `notekpr-sync@<profile>` through the system's
  service manager (D-Bus; no program is started) and clears that
  profile's folder setting while no CLI runs it, as `notekpr sync
  --no-dir` does. The window may learn which of the CLI's profiles keep a
  Markdown folder for the person, and where. Switching between the app's accounts (below) doesn't ask, and
  neither does adding *On this computer* (no server is involved): a
  script that switches gains nothing (it ends with its window, and the
  next account's window has storage of its own). System notifications of
  mentions ([desktop.md](desktop.md#notifications)) are shown by the app
  for the window: a script can make it show text as notekpr's (cut short)
  and nothing more, and what a click hands back to the window is a vault,
  note and thread id, checked to be ids. Downloads (exports, attachments) go to the Downloads folder under
  a name of their own, never over a file, as in a browser — a script could
  put files there too, as on the web. Its CSP is the web app's, with the
  chosen server (and Tauri's IPC) in `connect-src`; Tauri's prototype
  freezing is on.
* **Updates** ([desktop.md](desktop.md#update-it)): the app never
  updates itself, nor downloads anything to run. It asks the open
  account's server for its version (`GET /info`, without credentials,
  following no redirect) when it starts and every hour, nobody else, and
  logs nothing the server answers; it says when that is a newer release,
  with a link to the docs' page on updating, which is built into the app.
  A server can make it say that a release is out, or not, and nothing
  more; a script in the window can only hide the bar.
* **Accounts** ([desktop.md](desktop.md#accounts)): the app keeps one
  account per server added after that yes (the app asks before it
  contacts a new address at all, and doesn't follow it if it redirects
  elsewhere), and *On this computer* if chosen. Each account has a random
  id, and under it a webview profile and a Markdown folder profile of its
  own, so nothing of one server's session ever goes to another. Accounts
  from 0.17.0, before there were accounts, keep their webview profile's
  name (the host and 48 bits of the address's hash): the account open at
  the upgrade keeps it, and a server used before that and added again
  finds it only if its address has no path and that name holds its host
  in full. Only the open account's window and folder run, the open
  account is fixed when the app starts, and switching starts the app
  again with the other's. A folder profile runs only for the server its
  account names. The list is in the app's settings, nothing secret: each
  account's id and address (which the app shows as it knows it), and the
  name its window last reported, which is only a label beside that
  address. Removing an account asks in a system dialog and only hides it:
  its data stays. The app never moves to another account on a server's
  word or by itself (an unreachable server shows the list); the person
  picks one — or a script in the window, which gains nothing by it.
* **The Markdown folder** runs the CLI's own sync in the app, with this
  computer's device: the window hands over the device key, the account key
  it was approved for (its pin) and its session — never the account
  secret. The app checks that the session is this device's and this
  person's, that the server publishes that same account key, then unwraps
  the account secret from the device's envelope and keeps it only if it
  belongs to the pinned key, as the CLI does after an approval. A new
  session from the window is checked the same way before the folder uses
  it; the window saying it signed out stops the folder, and only the
  server saying so ends its session.
* **Only on this computer** ([desktop.md](desktop.md#only-on-this-computer)):
  the app runs the server's own code (the `notekpr-server` library) in its
  process, with its database and attachments under the app's data folder,
  and the window and the Markdown folder use it as they use any server:
  the same encryption, keys, membership logs and checks. The server inside
  learns what any server learns, and it is on the same computer. What
  differs:
  * **The app signs itself in; nothing else can.** The server inside has
    no sign-in of its own: no OIDC, no development mode, and its sign-in,
    token, agent and administration routes answer `404` like unknown paths
    ([protocol.md §3](protocol.md#3-authentication)). Instead the app's
    native side makes the one account's sessions, in the same process,
    and hands one to the window when the window has none that works (IPC
    `local_session`, only while the notes are on this computer); the
    window keeps it as after any sign-in. A script in the window gains
    nothing by asking: it gets what the window already holds. Ending a
    session is no boundary here (the app makes another), so the app offers
    no signing out and no sessions to end: the person's account on the
    computer is what guards the notes.
  * **Only the app turns it on.** The server library builds it with a
    constructor of its own, which only the app calls and which fixes
    everything above and below (loopback, the routes, no metrics, no web
    files, no OIDC, development mode or administration). Nothing in the
    server's settings, flags or environment selects it, the server's
    program never calls it, and development mode is untouched (still
    refused where reachable). Whether notes are on this computer is the
    app's own setting, changed only after a yes in a system dialog like
    the server; the window learns it from the app, never from a server.
  * **Loopback only.** It listens on `127.0.0.1`, on a port chosen at each
    start, and answers every request (the API, the WebSocket's upgrade,
    the health checks) whose `Host` isn't exactly `127.0.0.1:<port>` with
    `421`, so a web page under a name that resolves to 127.0.0.1 (DNS
    rebinding) gets nothing. A request from a web page at its own address
    (an `Origin` other than the app's) gets `403`, the WebSocket's upgrade
    too. Any program on the computer, another account's included, can
    connect; without a session's token (256 random bits, as on any
    server) it gets `GET /info`, `/healthz` and `/readyz`, and nothing
    else. A program
    running as the person can read the app's data anyway, as the CLI's
    ([Local storage](#local-storage)).
  * **Its data** is the ciphertext any server holds, but the window's
    storage beside it holds the device key that opens it: a copy of the
    app's data folder opens the notes, as with *Keep this browser usable
    offline*. The app makes its data folder readable by the person's
    account only (`0700`), as the CLI does (one that is a link elsewhere
    keeps the rights of where it leads); disk encryption protects them
    from the rest. The recovery key is made and shown as on any server: if the
    window's storage is lost, it opens the notes again from the server's
    data. There is no copy anywhere else: a lost disk loses the notes but
    for the person's own copies, which the app suggests keeping: a
    Markdown folder, or the account's export (Markdown in a `.zip`,
    decrypted; imported, its vaults are new ones, without their history
    or comments).
  * **One version.** The app and the server inside are always the same
    release; an app update migrates its database as a server update does.

### Server hardening

* OIDC: authorization code with PKCE, `state` and `nonce`, ID token signature
  verified against the provider's JWKS (refreshed on key rotation), issuer and
  audience checked by `openidconnect`; HTTP redirects disabled and response
  sizes capped for provider calls; the provider's certificate is checked
  against the system trust store (plus an optional CA file). Only e-mail
  addresses the provider marks verified are used to find people, unless
  `--oidc-allow-unverified-email`.
* Identities are keyed by `iss`+`sub`, never e-mail. Authentication grants no
  vault access.
* Administration grants no vault access either. Admin clients are kept out
  of everything else by construction: the routes that serve vaults, notes,
  keys, people or the WebSocket only accept a session (`Principal`), which
  they never have; only the administration routes know their tokens. An
  admin-less server (`--adminless`) has no administrators among its people
  at all — people see only their own account and vaults — and is
  administered only by admin clients set up from the server's command line.
* Read-only mode (switched on, or the database at `max_storage_mb`) is
  checked under the write lock for pushes, and before anything else for
  every other change, with a short list of what stays writable (signing in
  and out, devices, revoking access, administration); a new route is
  refused until it is added there.
* A vault at its storage limit refuses new content (pushes, snapshots,
  files, undoing a deletion) inside the writing transaction, so nobody
  fills a shared instance past the limits by writing fast. Key rotations
  still go through, so a full vault never keeps a removed member's key
  current.
* Authorization is checked on every request and every WebSocket push (under the
  write lock, so a push can't race a removal); non-members get `404` so vault
  ids cannot be probed.
* Content must be encrypted with the current key: after a key rotation the
  server refuses updates and snapshots under older epochs (`stale_key`), so
  outdated clients can't keep writing content a removed member could read.
* Rate limits per client IP on the API and (stricter) on login, token and
  device-code endpoints; per-connection limits on presence messages and on
  WebSocket pushes and subscriptions; request size limits per route; catch-up
  pages capped in rows and bytes; a per-person cooldown on snapshots.
* Logs contain method, a redacted path and status — never tokens, query strings,
  bodies, names, user ids or IP addresses. No telemetry.
* Development mode (`--dev-mode`) allows password-less login and is announced in
  logs and on every page. The server refuses to start in dev mode on a
  non-loopback address, with an https public URL or with OIDC configured unless
  explicitly overridden; without dev mode, sessions of dev-mode accounts are
  ended and those accounts never become the first administrator.

## Residual risks and planned hardening

1. First-contact key substitution by a malicious server (mitigated only by
   fingerprint comparison).
2. Content authenticity with a colluding server: membership and content are
   signed (protocol §5.2), but someone who *could* write once (an editor
   since demoted or removed) still holds a valid signing key and could, with
   the server's help, add backdated content under an old key epoch. In a
   vault made before signatures were required from a vault's start, content
   the server places before the point where its owner required them is
   accepted unsigned; as positions are the server's word, someone holding
   the key (a viewer) could, with its help, pass off unsigned writing as
   such. Vaults made since require signatures from their start: no content
   is exempt. Recipients
   of single notes don't see the vault's log, so their clients don't check
   authors (their note keys are signed by an owner, so the keys themselves
   can't be swapped).
3. Metadata visible to the server (sizes, timing, social graph).
4. Browser key storage relies on the browser profile's security.
5. Post-quantum: keys are sealed with a hybrid KEM (above), and the
   membership log is signed with hybrid signatures once it has the
   signers' post-quantum keys (above), which apps then seal to: a server
   can no longer hide them from an app that hasn't seen them. What's left
   to someone who can forge Ed25519, with the server: a vault whose owner
   never opens notekpr again and has no post-quantum keys (entries forged
   in their name still verify, until they're removed or demoted); a log
   shown for the first time (a new member trusts whoever made the vault, as
   in 1); a grant from an owner whose keys the proof doesn't show, in a
   vault from before (such a proof can leave them out, protocol.md §5.1);
   device approvals and recovery updates without their second half, which
   the server still takes (until #84): with a stolen session, even
   without the server, a device row it believes (no account secret in it)
   or a replaced recovery envelope (the person's recovery key stops
   working);
   an invitation as the person invited sees it, when their apps never
   pinned the inviter's post-quantum keys; for 90 days after an owner's
   apps first see their server take hybrid signatures, an invitation made
   up in that owner's name and dated before then (their app adds the second
   half to the ones it made before, and can't tell those from a forgery) —
   and in a new browser or on a new device, whose settings the server can
   hand over from before, "first" can be when it signs in. No app adds a
   second half to an invitation made after 2027-03-01, so from 2027-05-30,
   when the last one it could still add one to expires, none of this is
   left;
   and
   who wrote what — updates, snapshots, comments and
   public links stay Ed25519, so someone who holds a key but may not write
   could, with the server, pass off writing as a writer's. The hybrid
   signatures protect who gets keys, not who wrote what.
6. Someone who leaves on their own still knows the key until the owners'
   apps renew it (above): content written in between is readable to them
   with the server's help.
7. People a single note is shared with see only the part of the vault's
   log that shows who its owners are, so with the server's help an owner
   removed since could still give them a note key. Who made the vault is
   trusted the first time.
8. Invitations by address: who has an address is the server's word (its
   identity provider's, as for signing in), and an owner's app adds
   whoever accepts one without asking. A malicious server can therefore
   hand an invitation to `bob@…` to another account — even one the owner
   knows as someone else — and that account joins; the apps then say
   "Mallory accepted your invitation to bob@…", and the owner can remove
   them. Invitations by account (someone one shares with already, picked
   by name) can't be moved. Planned: a proof of the address the server
   can't redirect (an invitation code the inviter sends outside notekpr).
   Also, the server keeps an invitation's signature, so until 90
   days after it was made it could show one that was cancelled (or that
   expired) to its person again, and an owner's app would add them if they
   accepted it — they did want it once, but the owner had changed their
   mind. Declining isn't signed: a server can keep showing a declined
   invitation, though it can't accept it for them. It knows the addresses
   people invite, also of people with no account here, until the
   invitation ends. Whether an address has an account doesn't show in the
   answer to an invitation, but how long the server takes to answer isn't
   made constant.
9. Public links: a reader can't tell whether the copy is the newest (a
   server can show an older one, or none), and while none of its maker's
   apps runs, the page shows the copy last put up — also after someone
   removed something from the note — with its date. Whoever made a link
   keeps its keys (above) until the link is made anew. When a link is
   turned off, the server could hide that from the maker's devices that
   haven't seen it — those that haven't loaded the person's synced settings
   since, and every one of them when another owner turned it off — which
   would go on putting up copies under it. Whoever writes the note
   decides what the public sees, with no step in between: a change goes
   out within seconds while the maker's apps run.
