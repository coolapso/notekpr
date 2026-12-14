//! Comments on notes (docs/comments.md).
//!
//! A note's comments live in their own object, `c_<note id>`
//! ([`comments_object`](crate::protocol::comments_object)): an append-only
//! list of records, one per update in the vault's log, encrypted with the
//! note's key. Nothing is changed or removed in place: an edit, a deletion or
//! a resolve is a new record pointing at an earlier one, and every client
//! folds the list into threads the same way ([`threads`]).
//!
//! Each record is signed by its author over its content (not its
//! ciphertext), so it still verifies when it is encrypted again under
//! another key — when a note is shared with its existing comments.
//!
//! A comment's text may mention people (`@Name`): the record lists them by
//! user id ([`find_mentions`]), inside the encryption, and each person's own
//! devices notice it ([`mentions_of`]). Exports hold a note's threads as a
//! Markdown file of their own ([`to_markdown`]).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::b64;
use crate::crypto;
use crate::doc::NoteDoc;
use crate::keys::{AccountPublic, AccountSecret};

/// Longest comment, in characters.
pub const MAX_BODY_CHARS: usize = 10_000;
/// Longest quote of the commented text kept with a comment, in characters.
pub const MAX_QUOTE_CHARS: usize = 300;
/// Most people one comment mentions.
pub const MAX_MENTIONS: usize = 50;
/// Longest encoded position in the note's text.
const MAX_POSITION_BYTES: usize = 256;
const MAX_ID_LEN: usize = 64;
/// Longest user id (authors, mentions).
const MAX_USER_LEN: usize = 256;

const COMMENT_DOMAIN: &str = "notekpr/v1/sig/comment";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CommentError {
    #[error("not a comment record: {0}")]
    Format(String),
    #[error("invalid comment: {0}")]
    Invalid(&'static str),
}

/// Where a comment is: the commented text's first and last characters (yrs
/// sticky positions, so they follow the text through edits), and the text
/// itself as it was.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    #[serde(with = "b64")]
    pub start: Vec<u8>,
    #[serde(with = "b64")]
    pub end: Vec<u8>,
    pub quote: String,
}

/// What a record does.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    /// Starts a thread on some text.
    Comment {
        body: String,
        anchor: Anchor,
    },
    Reply {
        thread: String,
        body: String,
    },
    /// A new text for one of the author's own comments or replies.
    Edit {
        target: String,
        body: String,
    },
    /// Removes a comment (its whole thread) or a reply: by its author or a
    /// vault owner.
    Delete {
        target: String,
    },
    Resolve {
        thread: String,
    },
    Reopen {
        thread: String,
    },
    /// A kind of record from a newer release: kept as signed (a newer app
    /// reads it from the local copy), but it changes nothing here.
    #[serde(other)]
    Other,
}

/// One record of a note's comments.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Random, unique among the note's records.
    pub id: String,
    /// User id of who wrote it (and signed it).
    pub author: String,
    /// Unix milliseconds, as the author's device saw it.
    pub created: i64,
    #[serde(flatten)]
    pub action: Action,
    /// The people its text mentions (`@Name`), by user id: only with a text
    /// (a comment, a reply or an edit, whose list replaces the comment's).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
}

fn valid_user(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_USER_LEN && !s.chars().any(char::is_control)
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ID_LEN
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn check_body(body: &str) -> Result<(), CommentError> {
    if body.trim().is_empty() {
        return Err(CommentError::Invalid("a comment can't be empty"));
    }
    if body.chars().count() > MAX_BODY_CHARS {
        return Err(CommentError::Invalid(
            "a comment is at most 10 000 characters",
        ));
    }
    Ok(())
}

impl Record {
    pub fn new(author: &str, created: i64, action: Action) -> Self {
        Record {
            id: crate::random_id(),
            author: author.to_string(),
            created,
            action,
            mentions: Vec::new(),
        }
    }

    /// The same record, mentioning `people` (user ids, see [`find_mentions`]).
    pub fn mentioning(mut self, people: Vec<String>) -> Self {
        self.mentions = people;
        self
    }

    /// Whether it is well formed (records from others are checked too).
    pub fn check(&self) -> Result<(), CommentError> {
        if !valid_id(&self.id) {
            return Err(CommentError::Invalid("bad record id"));
        }
        if !valid_user(&self.author) {
            return Err(CommentError::Invalid("bad author"));
        }
        if !self.mentions.is_empty() {
            if !matches!(
                self.action,
                Action::Comment { .. } | Action::Reply { .. } | Action::Edit { .. } | Action::Other
            ) {
                return Err(CommentError::Invalid("only a text mentions people"));
            }
            if self.mentions.len() > MAX_MENTIONS {
                return Err(CommentError::Invalid(
                    "a comment mentions at most 50 people",
                ));
            }
            for (i, m) in self.mentions.iter().enumerate() {
                if !valid_user(m) || self.mentions[..i].contains(m) {
                    return Err(CommentError::Invalid("bad mention"));
                }
            }
        }
        match &self.action {
            Action::Comment { body, anchor } => {
                check_body(body)?;
                if anchor.start.len() > MAX_POSITION_BYTES
                    || anchor.end.len() > MAX_POSITION_BYTES
                    || anchor.quote.chars().count() > MAX_QUOTE_CHARS
                {
                    return Err(CommentError::Invalid("bad position"));
                }
            }
            Action::Reply { thread, body } => {
                check_body(body)?;
                if !valid_id(thread) {
                    return Err(CommentError::Invalid("bad thread"));
                }
            }
            Action::Edit { target, body } => {
                check_body(body)?;
                if !valid_id(target) {
                    return Err(CommentError::Invalid("bad target"));
                }
            }
            Action::Delete { target } => {
                if !valid_id(target) {
                    return Err(CommentError::Invalid("bad target"));
                }
            }
            Action::Resolve { thread } | Action::Reopen { thread } => {
                if !valid_id(thread) {
                    return Err(CommentError::Invalid("bad thread"));
                }
            }
            Action::Other => {}
        }
        Ok(())
    }
}

/// A record as its author signed it: the plaintext of one update of a
/// comments object.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Signed {
    /// The record's JSON, exactly as signed.
    #[serde(with = "b64")]
    pub record: Vec<u8>,
    #[serde(with = "b64")]
    pub signature: Vec<u8>,
}

fn statement(vault_id: &str, note_id: &str, record: &[u8]) -> Vec<u8> {
    crypto::statement(
        COMMENT_DOMAIN,
        &[vault_id.as_bytes(), note_id.as_bytes(), record],
    )
}

impl Signed {
    /// Sign `record` (checked first) as its author, for note `note_id`.
    pub fn sign(
        account: &AccountSecret,
        vault_id: &str,
        note_id: &str,
        record: &Record,
    ) -> Result<Signed, CommentError> {
        record.check()?;
        if record.action == Action::Other {
            return Err(CommentError::Invalid("unknown kind of record"));
        }
        let bytes = serde_json::to_vec(record).map_err(|e| CommentError::Format(e.to_string()))?;
        let signature = account.sign(&statement(vault_id, note_id, &bytes)).to_vec();
        Ok(Signed {
            record: bytes,
            signature,
        })
    }

    /// The record, if well formed (not whether its signature holds).
    pub fn decode(&self) -> Result<Record, CommentError> {
        let r: Record = serde_json::from_slice(&self.record)
            .map_err(|e| CommentError::Format(e.to_string()))?;
        r.check()?;
        Ok(r)
    }

    /// Whether `key` signed it for note `note_id` of vault `vault_id`.
    pub fn verify(&self, key: &AccountPublic, vault_id: &str, note_id: &str) -> bool {
        crypto::ed25519_verify(
            &key.sign_public,
            &statement(vault_id, note_id, &self.record),
            &self.signature,
        )
        .is_ok()
    }

    pub fn to_payload(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    pub fn from_payload(payload: &[u8]) -> Result<Signed, CommentError> {
        serde_json::from_slice(payload).map_err(|e| CommentError::Format(e.to_string()))
    }
}

/// One record of a note's comments as kept locally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub signed: Signed,
    pub record: Record,
    /// Its place in the vault's log; `None` while it isn't stored yet.
    pub seq: Option<i64>,
    /// The newest key epoch a stored copy of it is encrypted with (0 while
    /// it isn't stored): whether people the note is shared with can read it.
    pub epoch: u32,
}

/// A note's comment records, in log order.
#[derive(Clone, Debug, Default)]
pub struct CommentLog {
    entries: Vec<Entry>,
    by_id: HashMap<String, usize>,
}

impl CommentLog {
    /// Add a record (idempotent). The same record may come twice: sent
    /// before it was stored, or encrypted again when the note was shared.
    /// A different record under a known id is ignored. `epoch`: the key
    /// epoch this copy is encrypted with. Returns whether the log changed.
    pub fn insert(
        &mut self,
        signed: Signed,
        seq: Option<i64>,
        epoch: u32,
    ) -> Result<bool, CommentError> {
        let record = signed.decode()?;
        if let Some(&i) = self.by_id.get(&record.id) {
            let e = &mut self.entries[i];
            if e.signed != signed {
                return Ok(false);
            }
            e.epoch = e.epoch.max(epoch);
            return Ok(match (e.seq, seq) {
                (None, Some(s)) => {
                    e.seq = Some(s);
                    self.sort();
                    true
                }
                _ => false,
            });
        }
        self.entries.push(Entry {
            signed,
            record,
            seq,
            epoch,
        });
        self.sort();
        Ok(true)
    }

    /// Stored records by sequence number, then the ones not stored yet in
    /// the order they were made.
    fn sort(&mut self) {
        self.entries
            .sort_by_key(|e| (e.seq.is_none(), e.seq.unwrap_or(0)));
        self.by_id = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.record.id.clone(), i))
            .collect();
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The log as kept in a local copy (its records and their places).
    pub fn to_bytes(&self) -> Vec<u8> {
        let kept: Vec<Kept> = self
            .entries
            .iter()
            .map(|e| Kept {
                payload: e.signed.to_payload(),
                seq: e.seq,
                epoch: e.epoch,
            })
            .collect();
        serde_json::to_vec(&kept).unwrap_or_default()
    }

    /// A log kept with [`CommentLog::to_bytes`]; records that don't decode
    /// are left out.
    pub fn from_bytes(bytes: &[u8]) -> Result<CommentLog, CommentError> {
        let kept: Vec<Kept> =
            serde_json::from_slice(bytes).map_err(|e| CommentError::Format(e.to_string()))?;
        let mut log = CommentLog::default();
        for k in kept {
            if let Ok(s) = Signed::from_payload(&k.payload) {
                let _ = log.insert(s, k.seq, k.epoch);
            }
        }
        Ok(log)
    }
}

#[derive(Serialize, Deserialize)]
struct Kept {
    #[serde(with = "b64")]
    payload: Vec<u8>,
    seq: Option<i64>,
    #[serde(default)]
    epoch: u32,
}

/// How sure we are who wrote a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    /// Signed with a key we know for its author.
    Verified,
    /// We know no key for its author yet: a comment or reply is shown,
    /// marked as such; an edit, deletion or resolve doesn't count.
    Unknown,
}

/// A comment or reply as shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    /// The people `body` mentions (user ids).
    pub mentions: Vec<String>,
    pub created: i64,
    pub edited: bool,
    /// Not stored on the server yet.
    pub pending: bool,
    pub trust: Trust,
}

/// A comment with its replies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    pub root: Comment,
    pub anchor: Anchor,
    pub replies: Vec<Comment>,
    /// Who resolved it, when it is resolved.
    pub resolved_by: Option<String>,
}

/// Fold a note's records into its threads, oldest first. `check` says how
/// sure we are of each record's author (`None`: drop it, e.g. a bad
/// signature); `is_owner` whether a user owns the vault (owners delete any
/// comment). Edits count only by the target's author, deletions by its
/// author or an owner, and only from verified authors; records about
/// something unknown (deleted, or written before a note was shared with us)
/// are skipped.
pub fn threads(
    log: &CommentLog,
    check: impl Fn(&Entry) -> Option<Trust>,
    is_owner: impl Fn(&str) -> bool,
) -> Vec<Thread> {
    let mut threads: Vec<Thread> = Vec::new();
    // Comment or reply id → (thread index, reply index).
    let mut place: HashMap<String, (usize, Option<usize>)> = HashMap::new();
    let mut gone: Vec<bool> = Vec::new();
    for e in log.entries() {
        let Some(trust) = check(e) else { continue };
        let r = &e.record;
        let adds = matches!(r.action, Action::Comment { .. } | Action::Reply { .. });
        if !adds && trust != Trust::Verified {
            continue;
        }
        let shown = |body: &str| Comment {
            id: r.id.clone(),
            author: r.author.clone(),
            body: body.to_string(),
            mentions: r.mentions.clone(),
            created: r.created,
            edited: false,
            pending: e.seq.is_none(),
            trust,
        };
        let thread_of = |id: &str, place: &HashMap<String, (usize, Option<usize>)>| {
            place
                .get(id)
                .filter(|(_, reply)| reply.is_none())
                .map(|(t, _)| *t)
        };
        match &r.action {
            Action::Comment { body, anchor } => {
                if place.contains_key(&r.id) {
                    continue;
                }
                place.insert(r.id.clone(), (threads.len(), None));
                threads.push(Thread {
                    root: shown(body),
                    anchor: anchor.clone(),
                    replies: Vec::new(),
                    resolved_by: None,
                });
                gone.push(false);
            }
            Action::Reply { thread, body } => {
                let Some(t) = thread_of(thread, &place).filter(|t| !gone[*t]) else {
                    continue;
                };
                if place.contains_key(&r.id) {
                    continue;
                }
                place.insert(r.id.clone(), (t, Some(threads[t].replies.len())));
                threads[t].replies.push(shown(body));
            }
            Action::Edit { target, body } => {
                let Some(&(t, reply)) = place.get(target) else {
                    continue;
                };
                if gone[t] {
                    continue;
                }
                let c = match reply {
                    None => &mut threads[t].root,
                    Some(i) => &mut threads[t].replies[i],
                };
                if c.author == r.author && !c.body.is_empty() {
                    c.body = body.clone();
                    c.mentions = r.mentions.clone();
                    c.edited = true;
                }
            }
            Action::Delete { target } => {
                let Some(&(t, reply)) = place.get(target) else {
                    continue;
                };
                let author = match reply {
                    None => &threads[t].root.author,
                    Some(i) => &threads[t].replies[i].author,
                };
                if *author != r.author && !is_owner(&r.author) {
                    continue;
                }
                match reply {
                    None => gone[t] = true,
                    // Emptied, not removed: later replies keep their places.
                    Some(i) => threads[t].replies[i].body.clear(),
                }
            }
            Action::Resolve { thread } => {
                if let Some(t) = thread_of(thread, &place) {
                    threads[t].resolved_by = Some(r.author.clone());
                }
            }
            Action::Reopen { thread } => {
                if let Some(t) = thread_of(thread, &place) {
                    threads[t].resolved_by = None;
                }
            }
            Action::Other => {}
        }
    }
    threads
        .into_iter()
        .zip(gone)
        .filter(|(_, gone)| !gone)
        .map(|(mut t, _)| {
            t.replies.retain(|c| !c.body.is_empty());
            t
        })
        .collect()
}

/// An anchor on `doc`'s text from byte `start` to byte `end`; `None` for an
/// empty or out-of-range selection. The ends stick to the first and last
/// commented characters, so typing right before or after the text doesn't
/// add to it.
pub fn anchor(doc: &NoteDoc, start: usize, end: usize) -> Option<Anchor> {
    use yrs::updates::encoder::Encode;
    let text = doc.text();
    if start >= end
        || end > text.len()
        || !text.is_char_boundary(start)
        || !text.is_char_boundary(end)
    {
        return None;
    }
    let s = doc.sticky(start, true)?;
    let e = doc.sticky(end, false)?;
    let quote: String = text[start..end].chars().take(MAX_QUOTE_CHARS).collect();
    Some(Anchor {
        start: s.encode_v1(),
        end: e.encode_v1(),
        quote,
    })
}

/// Where `anchor`'s text is in `doc` now, as byte offsets; `None` when it
/// was deleted (or can't be found).
pub fn locate(doc: &NoteDoc, anchor: &Anchor) -> Option<(usize, usize)> {
    use yrs::updates::decoder::Decode;
    let s = yrs::StickyIndex::decode_v1(&anchor.start).ok()?;
    let e = yrs::StickyIndex::decode_v1(&anchor.end).ok()?;
    let (s, e) = (doc.resolve_sticky(&s)?, doc.resolve_sticky(&e)?);
    (s < e).then_some((s, e))
}

// ------------------------------------------------------------ mentions

/// Someone a comment may mention: their user id and their name.
pub type Person = (String, String);

/// What [`find_mentions`] found in a text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The people mentioned, by user id: each once, in the order they come.
    pub ids: Vec<String>,
    /// Words after an `@` that name nobody who may be mentioned.
    pub unknown: Vec<String>,
}

/// Whether an `@` after `prev` may start a mention: at the start, after a
/// space or punctuation — not inside a word or an e-mail address.
fn starts_mention(prev: Option<char>) -> bool {
    prev.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '.' | '-' | '+' | '@'))
}

/// The length in bytes of `name` at the start of `rest` (in any case), when
/// it is there as a whole: not followed by a letter or a digit.
fn name_at(rest: &str, name: &str) -> Option<usize> {
    let mut chars = rest.char_indices();
    for n in name.chars() {
        let (_, c) = chars.next()?;
        if !c.to_lowercase().eq(n.to_lowercase()) {
            return None;
        }
    }
    match chars.next() {
        Some((_, c)) if c.is_alphanumeric() => None,
        Some((i, _)) => Some(i),
        None => Some(rest.len()),
    }
}

/// Every `@…` in `text` that may be a mention: its byte range (with the
/// `@`) and whom of `people` it names (`None`: nobody). Longer names win,
/// so `@Ann Lee` is Ann Lee even when there is an Ann too.
fn scan(text: &str, people: &[Person]) -> Vec<(std::ops::Range<usize>, Option<usize>)> {
    let mut order: Vec<usize> = (0..people.len())
        .filter(|&i| !people[i].1.trim().is_empty())
        .collect();
    order.sort_by_key(|&i| std::cmp::Reverse(people[i].1.trim().chars().count()));
    let mut out = Vec::new();
    let mut prev = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '@' && starts_mention(prev) {
            let rest = &text[at + 1..];
            let named = order
                .iter()
                .find_map(|&p| name_at(rest, people[p].1.trim()).map(|len| (p, len)));
            let (len, who) = match named {
                Some((p, len)) => (len, Some(p)),
                None => {
                    let word: usize = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
                        .map(char::len_utf8)
                        .sum();
                    (rest[..word].trim_end_matches(['.', '-', '_']).len(), None)
                }
            };
            if len > 0 {
                let end = at + 1 + len;
                out.push((at..end, who));
                while chars.peek().is_some_and(|(i, _)| *i < end) {
                    chars.next();
                }
                prev = text[..end].chars().next_back();
                continue;
            }
        }
        prev = Some(c);
    }
    out
}

/// Whom `text` mentions: `@` and the name of one of `people` (in any case),
/// at the start or after a space or punctuation, and not followed by a
/// letter or a digit. Nobody else can be mentioned: the people who may be
/// are the caller's choice (a vault's members).
pub fn find_mentions(text: &str, people: &[Person]) -> Found {
    let mut found = Found::default();
    for (range, who) in scan(text, people) {
        match who {
            Some(p) => {
                if !found.ids.contains(&people[p].0) {
                    found.ids.push(people[p].0.clone());
                }
            }
            None => {
                let word = text[range.start + 1..range.end].to_string();
                if !found.unknown.contains(&word) {
                    found.unknown.push(word);
                }
            }
        }
    }
    found
}

/// `text` in pieces to show: plain text, and each `@Name` of `people`
/// with the user id it mentions.
pub fn split_mentions<'t, 'p>(
    text: &'t str,
    people: &'p [Person],
) -> Vec<(&'t str, Option<&'p str>)> {
    let mut out = Vec::new();
    let mut last = 0;
    for (range, who) in scan(text, people) {
        let Some(p) = who else { continue };
        if range.start > last {
            out.push((&text[last..range.start], None));
        }
        out.push((&text[range.clone()], Some(people[p].0.as_str())));
        last = range.end;
    }
    if last < text.len() {
        out.push((&text[last..], None));
    }
    out
}

/// A comment or reply that mentions someone, as their devices show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    /// The thread: its comment's id.
    pub thread: String,
    /// The comment or reply that mentions them.
    pub comment: String,
    pub author: String,
    pub body: String,
    pub created: i64,
    /// The place in the vault's log of the record that first mentioned them
    /// in it: what "read up to" is compared with (log places can't be
    /// faked by a device's clock).
    pub seq: i64,
    /// The text the thread is about.
    pub quote: String,
    pub resolved: bool,
}

/// Whether any record of `log` mentions `user` (cheap: nothing is
/// verified). Only then is it worth folding for [`mentions_of`].
pub fn mentions_anyone(log: &CommentLog, user: &str) -> bool {
    log.entries()
        .iter()
        .any(|e| e.record.mentions.iter().any(|m| m == user))
}

/// The comments and replies of `threads` (folded from `log`) that mention
/// `user` now, written by others, in log order.
pub fn mentions_of(log: &CommentLog, threads: &[Thread], user: &str) -> Vec<Mention> {
    let all = || {
        threads
            .iter()
            .flat_map(|t| std::iter::once(&t.root).chain(&t.replies))
    };
    let authors: HashMap<&str, &str> = all().map(|c| (c.id.as_str(), c.author.as_str())).collect();
    // Comment id → where its author first mentioned `user` in it.
    let mut first: HashMap<&str, i64> = HashMap::new();
    for e in log.entries() {
        let (Some(seq), r) = (e.seq, &e.record) else {
            continue;
        };
        if !r.mentions.iter().any(|m| m == user) {
            continue;
        }
        let target = match &r.action {
            Action::Comment { .. } | Action::Reply { .. } => r.id.as_str(),
            Action::Edit { target, .. } => target.as_str(),
            _ => continue,
        };
        if authors.get(target) == Some(&r.author.as_str()) {
            first.entry(target).or_insert(seq);
        }
    }
    let mut out = Vec::new();
    for t in threads {
        for c in std::iter::once(&t.root).chain(&t.replies) {
            if c.author == user || !c.mentions.iter().any(|m| m == user) {
                continue;
            }
            let Some(&seq) = first.get(c.id.as_str()) else {
                continue;
            };
            out.push(Mention {
                thread: t.root.id.clone(),
                comment: c.id.clone(),
                author: c.author.clone(),
                body: c.body.clone(),
                created: c.created,
                seq,
                quote: t.anchor.quote.clone(),
                resolved: t.resolved_by.is_some(),
            });
        }
    }
    out.sort_by_key(|m| m.seq);
    out
}

/// Which mentions someone has read, kept in their encrypted preferences
/// (synced between their devices): everything up to a place in each
/// vault's log, and single ones read after it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct MentionsRead {
    /// Vault id → read up to this place in its log ([`Mention::seq`]).
    #[serde(default)]
    pub mentions_seen: std::collections::BTreeMap<String, i64>,
    /// Comment ids read one by one, the latest last.
    #[serde(default)]
    pub mentions_read: Vec<String>,
}

/// Most single mentions kept as read; the oldest go first (by then they
/// are usually below a vault's "read up to").
const MAX_READ: usize = 500;

impl MentionsRead {
    pub fn is_read(&self, vault: &str, m: &Mention) -> bool {
        self.mentions_seen.get(vault).is_some_and(|s| m.seq <= *s)
            || self.mentions_read.contains(&m.comment)
    }

    /// Mark one read. Returns whether that changed anything.
    pub fn mark(&mut self, vault: &str, m: &Mention) -> bool {
        if self.is_read(vault, m) {
            return false;
        }
        self.mentions_read.push(m.comment.clone());
        let extra = self.mentions_read.len().saturating_sub(MAX_READ);
        self.mentions_read.drain(..extra);
        true
    }

    /// Mark all of a vault's `mentions` read. Returns whether that changed
    /// anything.
    pub fn mark_all(&mut self, vault: &str, mentions: &[Mention]) -> bool {
        let Some(top) = mentions.iter().map(|m| m.seq).max() else {
            return false;
        };
        let seen = self.mentions_seen.entry(vault.to_string()).or_insert(0);
        if top <= *seen {
            return false;
        }
        *seen = top;
        // What that covers needs no entry of its own.
        self.mentions_read
            .retain(|c| !mentions.iter().any(|m| m.comment == *c && m.seq <= top));
        true
    }

    /// Take in what another device marked read.
    pub fn merge(&mut self, other: &MentionsRead) {
        for (v, s) in &other.mentions_seen {
            let mine = self.mentions_seen.entry(v.clone()).or_insert(*s);
            *mine = (*mine).max(*s);
        }
        for c in &other.mentions_read {
            if !self.mentions_read.contains(c) {
                self.mentions_read.push(c.clone());
            }
        }
        let extra = self.mentions_read.len().saturating_sub(MAX_READ);
        self.mentions_read.drain(..extra);
    }
}

// ------------------------------------------------------------ exports

/// The folder of an export that holds the notes' comments: a note's at
/// [`export_path`]. Imports leave it out.
pub const EXPORT_DIR: &str = "_comments";

/// Where the comments of the note at `note_path` go in an export.
pub fn export_path(note_path: &str) -> String {
    format!("{EXPORT_DIR}/{note_path}")
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `ms` (Unix milliseconds) as `2026-10-22 14:03 UTC`.
pub fn utc_minute(ms: i64) -> String {
    let minutes = ms.div_euclid(60_000);
    let (days, min) = (minutes.div_euclid(1440), minutes.rem_euclid(1440));
    let date = crate::dates::Date::from_days(days);
    format!("{date} {:02}:{:02} UTC", min / 60, min % 60)
}

/// A note's threads as a Markdown file of their own, for exports: each
/// under a heading quoting the text it is about, in the order of that text
/// in `doc` (threads whose text is gone last), then its comment and replies
/// with their authors' names (`name`) and times. `None` without threads.
pub fn to_markdown(
    title: &str,
    doc: Option<&NoteDoc>,
    threads: &[Thread],
    name: impl Fn(&str) -> String,
) -> Option<String> {
    if threads.is_empty() {
        return None;
    }
    let mut placed: Vec<(Option<usize>, &Thread)> = threads
        .iter()
        .map(|t| (doc.and_then(|d| locate(d, &t.anchor)).map(|r| r.0), t))
        .collect();
    placed.sort_by_key(|(at, _)| at.unwrap_or(usize::MAX));
    let mut out = format!("# Comments on {}\n\n", one_line(title));
    for (at, t) in placed {
        out.push_str(&format!("## On “{}”\n\n", one_line(&t.anchor.quote)));
        if at.is_none() && doc.is_some() {
            out.push_str("*The text this is about has been deleted.*\n\n");
        }
        if let Some(by) = &t.resolved_by {
            out.push_str(&format!("*Resolved by {}.*\n\n", name(by)));
        }
        for (i, c) in std::iter::once(&t.root).chain(&t.replies).enumerate() {
            out.push_str(&format!("**{}**", one_line(&name(&c.author))));
            if i > 0 {
                out.push_str(" · reply");
            }
            out.push_str(&format!(" · {}", utc_minute(c.created)));
            if c.edited {
                out.push_str(" · edited");
            }
            out.push_str("\n\n");
            for line in c.body.lines() {
                out.push_str(if line.trim().is_empty() { ">" } else { "> " });
                out.push_str(line.trim_end());
                out.push('\n');
            }
            out.push('\n');
        }
    }
    Some(out.trim_end().to_string() + "\n")
}

#[cfg(test)]
mod tests;
