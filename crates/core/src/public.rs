//! Public links (docs/protocol.md §5.7): a note anyone with its link can
//! read, without an account.
//!
//! The link is `<server>/p/<id>#<read key>`. Whoever makes it holds two
//! secrets: the *read key*, which encrypts the note's copy and its files and
//! travels in the link's fragment (browsers never send it to the server),
//! and the seed of an Ed25519 key that signs each copy. The link's id is
//! derived from that key's public half, so a reader checks that a copy was
//! put up by whoever holds the link's keys — not by the server, nor by
//! anyone else who has the link. Only the apps of the owner who made the
//! link hold them, sealed under their account key ([`LinkKeys::seal`]).
//!
//! The copy ([`PublicNote`]) holds the note's name, icon, text and the files
//! it shows or links to. Its internal links are rewritten first ([`plan`]),
//! so that no folder or other note's name the reader can't see is in it.
//! Each file is stored under the hash of its ciphertext ([`file_id`]), which
//! the signed copy names.

use std::collections::BTreeMap;

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::crypto::{self, Key32, Purpose};
use crate::doc::{Entry, EntryKind, Picture};
use crate::engine::VaultReplica;
use crate::keys::AccountSecret;
use crate::markdown::{self, Link, LinkKind, Resolver};
use crate::paths;

/// BLAKE3 context deriving a link's id from its public key.
pub const ID_CONTEXT: &str = "notekpr v1 public link id";
/// Domain of a copy's signature.
const COPY_SIGNATURE: &str = "notekpr/v1/sig/public-copy";
/// The envelope epoch of copies and files: a link's keys never change (a
/// new link has new ones).
const EPOCH: u32 = 1;
/// The newest [`PublicNote`] format this build reads and writes.
pub const COPY_VERSION: u32 = 1;
/// Where a public page is, before its id.
pub const PAGE_PREFIX: &str = "/p/";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PublicError {
    #[error("the link is incomplete or damaged")]
    Malformed,
    #[error("the page doesn't belong to this link")]
    WrongKey,
    #[error("the page's signature doesn't check out")]
    Signature,
    #[error("the page can't be decrypted with this link")]
    Decrypt,
    #[error("the page was made by a newer notekpr (format {0})")]
    Version(u32),
    #[error("a file doesn't match the page")]
    File,
}

pub type Result<T> = std::result::Result<T, PublicError>;

// ---------------------------------------------------------------- the link

/// A link's two secrets: the read key (in the link) and the seed of its
/// signing key (never in it).
#[derive(Clone)]
pub struct LinkKeys {
    read: Key32,
    sign: Key32,
}

impl Drop for LinkKeys {
    fn drop(&mut self) {
        self.read.zeroize();
        self.sign.zeroize();
    }
}

impl std::fmt::Debug for LinkKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkKeys").field("id", &self.id()).finish()
    }
}

impl LinkKeys {
    pub fn generate() -> Self {
        LinkKeys {
            read: crypto::random_bytes(),
            sign: crypto::random_bytes(),
        }
    }

    /// The public half of the signing key, which the server keeps.
    pub fn verify_key(&self) -> Key32 {
        crypto::ed25519_public(&self.sign)
    }

    /// The link's id ([`link_id`]).
    pub fn id(&self) -> String {
        link_id(&self.verify_key())
    }

    /// Both secrets, sealed under `account`'s key for the note `object_id`
    /// of `vault_id` (the `key_envelope`): only that person's apps open it,
    /// and only for that note and link.
    pub fn seal(
        &self,
        account: &AccountSecret,
        user_id: &str,
        vault_id: &str,
        object_id: &str,
    ) -> Vec<u8> {
        let id = self.id();
        let mut pt = [0u8; 64];
        pt[..32].copy_from_slice(&self.read);
        pt[32..].copy_from_slice(&self.sign);
        let ct = crypto::seal_sym(
            &account.sym,
            0,
            Purpose::PublicLink,
            &envelope_context(user_id, vault_id, object_id, &id),
            &pt,
        );
        pt.zeroize();
        ct
    }

    /// [`seal`](Self::seal)'s envelope opened again, if it is the link `id`
    /// of that note.
    pub fn open(
        account: &AccountSecret,
        user_id: &str,
        vault_id: &str,
        object_id: &str,
        id: &str,
        envelope: &[u8],
    ) -> Result<Self> {
        let mut pt = crypto::open_sym(
            &account.sym,
            Purpose::PublicLink,
            &envelope_context(user_id, vault_id, object_id, id),
            envelope,
        )
        .map_err(|_| PublicError::Decrypt)?;
        if pt.len() != 64 {
            pt.zeroize();
            return Err(PublicError::Malformed);
        }
        let keys = LinkKeys {
            read: pt[..32].try_into().expect("32 bytes"),
            sign: pt[32..].try_into().expect("32 bytes"),
        };
        pt.zeroize();
        if keys.id() != id {
            return Err(PublicError::WrongKey);
        }
        Ok(keys)
    }

    /// The part of the link after `#`: the read key.
    pub fn fragment(&self) -> String {
        BASE64URL_NOPAD.encode(&self.read)
    }

    /// The whole link, on the server at `origin` (`https://notes.example`).
    pub fn address(&self, origin: &str) -> String {
        format!(
            "{}{PAGE_PREFIX}{}#{}",
            origin.trim_end_matches('/'),
            self.id(),
            self.fragment()
        )
    }

    /// What a reader of the link has.
    pub fn reader(&self) -> Reader {
        Reader {
            id: self.id(),
            read: self.read,
        }
    }

    /// `note` encrypted and signed, to put up.
    pub fn seal_copy(&self, note: &PublicNote) -> SealedCopy {
        let id = self.id();
        let json = serde_json::to_vec(note).expect("a public note serializes");
        let copy = crypto::seal_sym(
            &self.read,
            EPOCH,
            Purpose::PublicCopy,
            &[id.as_bytes()],
            &json,
        );
        let signature = crypto::ed25519_sign(&self.sign, &copy_statement(&id, &copy)).to_vec();
        SealedCopy { copy, signature }
    }

    /// One of the copy's files, encrypted: its id ([`file_id`]) and bytes.
    pub fn seal_file(&self, bytes: &[u8]) -> (String, Vec<u8>) {
        let id = self.id();
        let ct = crypto::seal_sym(
            &self.read,
            EPOCH,
            Purpose::PublicFile,
            &[id.as_bytes()],
            bytes,
        );
        (file_id(&ct), ct)
    }
}

fn envelope_context<'a>(
    user_id: &'a str,
    vault_id: &'a str,
    object_id: &'a str,
    id: &'a str,
) -> [&'a [u8]; 4] {
    [
        user_id.as_bytes(),
        vault_id.as_bytes(),
        object_id.as_bytes(),
        id.as_bytes(),
    ]
}

/// A copy as put up: its ciphertext and signature.
#[derive(Clone, Debug)]
pub struct SealedCopy {
    pub copy: Vec<u8>,
    pub signature: Vec<u8>,
}

/// A link's id: the first 16 bytes of the BLAKE3 hash (derive-key mode,
/// [`ID_CONTEXT`]) of its public key, in hex.
pub fn link_id(verify_key: &Key32) -> String {
    HEXLOWER.encode(&crypto::kdf_hash(ID_CONTEXT, verify_key)[..16])
}

/// A file's id: the BLAKE3 hash of its ciphertext, in hex.
pub fn file_id(ciphertext: &[u8]) -> String {
    HEXLOWER.encode(blake3::hash(ciphertext).as_bytes())
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_link_id(s: &str) -> bool {
    lower_hex(s, 32)
}

pub fn valid_file_id(s: &str) -> bool {
    lower_hex(s, 64)
}

fn copy_statement(id: &str, copy: &[u8]) -> Vec<u8> {
    crypto::statement(COPY_SIGNATURE, &[id.as_bytes(), copy])
}

/// Whether `signature` is the link `id`'s on `copy`, `verify_key` being the
/// link's (its id derives from it). The server checks it too.
pub fn verify_copy(id: &str, verify_key: &[u8], copy: &[u8], signature: &[u8]) -> Result<()> {
    let vk: Key32 = verify_key.try_into().map_err(|_| PublicError::Malformed)?;
    if link_id(&vk) != id {
        return Err(PublicError::WrongKey);
    }
    crypto::ed25519_verify(&vk, &copy_statement(id, copy), signature)
        .map_err(|_| PublicError::Signature)
}

/// The id and the fragment (if any) of a public link, from the whole
/// address, its path, or the bare id.
pub fn parse_address(s: &str) -> Option<(String, Option<String>)> {
    let s = s.trim();
    let (before, fragment) = match s.split_once('#') {
        Some((b, f)) => (b, Some(f.to_string()).filter(|f| !f.is_empty())),
        None => (s, None),
    };
    let before = before.split('?').next().unwrap_or(before);
    let id = match before.rfind(PAGE_PREFIX) {
        Some(at) => &before[at + PAGE_PREFIX.len()..],
        None => before,
    };
    let id = id.trim_end_matches('/');
    valid_link_id(id).then(|| (id.to_string(), fragment))
}

/// What reading a link takes: its id and read key.
pub struct Reader {
    pub id: String,
    read: Key32,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.read.zeroize();
    }
}

impl Reader {
    /// From the link's id and fragment (its part after `#`).
    pub fn new(id: &str, fragment: &str) -> Result<Self> {
        if !valid_link_id(id) {
            return Err(PublicError::Malformed);
        }
        let mut key = BASE64URL_NOPAD
            .decode(fragment.trim().as_bytes())
            .map_err(|_| PublicError::Malformed)?;
        let read: Option<Key32> = key.as_slice().try_into().ok();
        key.zeroize();
        Ok(Reader {
            id: id.to_string(),
            read: read.ok_or(PublicError::Malformed)?,
        })
    }

    /// The copy, once its signature checks out with `verify_key` (from
    /// which the link's id derives).
    pub fn open_copy(
        &self,
        verify_key: &[u8],
        copy: &[u8],
        signature: &[u8],
    ) -> Result<PublicNote> {
        verify_copy(&self.id, verify_key, copy, signature)?;
        let mut pt = crypto::open_sym(&self.read, Purpose::PublicCopy, &[self.id.as_bytes()], copy)
            .map_err(|_| PublicError::Decrypt)?;
        let note = PublicNote::parse(&pt);
        pt.zeroize();
        note
    }

    /// One of the copy's files, if `ciphertext` is the one named `file_id`.
    pub fn open_file(&self, file_id: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
        if self::file_id(ciphertext) != file_id {
            return Err(PublicError::File);
        }
        crypto::open_sym(
            &self.read,
            Purpose::PublicFile,
            &[self.id.as_bytes()],
            ciphertext,
        )
        .map_err(|_| PublicError::File)
    }
}

// ---------------------------------------------------------------- the copy

/// What a public link shows (JSON, encrypted under its read key).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PublicNote {
    pub v: u32,
    /// The note's name, without its folder or `.md`.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<Picture>,
    /// The Markdown, internal links rewritten ([`plan`]).
    #[serde(default)]
    pub text: String,
    /// File id → the file.
    #[serde(default)]
    pub files: BTreeMap<String, PublicFile>,
    /// The note is in the trash: nothing else is shown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// When it was put up (ms).
    #[serde(default)]
    pub published_at: i64,
}

/// One of a copy's files.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PublicFile {
    /// Its file name, without a folder.
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// The vault's attachment it was made from (they never change), so the
    /// maker's apps reuse it.
    pub of: String,
}

impl PublicNote {
    fn parse(json: &[u8]) -> Result<Self> {
        let mut n: PublicNote = serde_json::from_slice(json).map_err(|_| PublicError::Malformed)?;
        if n.v > COPY_VERSION {
            return Err(PublicError::Version(n.v));
        }
        n.icon = n
            .icon
            .and_then(|i| crate::doc::clean_icon(&i).ok().flatten());
        n.picture = n.picture.filter(|p| p.fits(Picture::ENTRY));
        Ok(n)
    }

    /// Whether it shows what `other` shows (when each was put up aside).
    pub fn same_as(&self, other: &PublicNote) -> bool {
        self.v == other.v
            && self.title == other.title
            && self.icon == other.icon
            && self.picture == other.picture
            && self.text == other.text
            && self.files == other.files
            && self.gone == other.gone
    }

    /// The file a link or embed target in the text names (`<file id>.png`).
    pub fn file_for(&self, target: &str) -> Option<&str> {
        let name = paths::file_name(target.trim());
        let stem = name.split('.').next().unwrap_or(name);
        self.files.get_key_value(stem).map(|(k, _)| k.as_str())
    }

    /// Attachment id → the id of the file made of it.
    pub fn files_by_attachment(&self) -> BTreeMap<String, String> {
        self.files
            .iter()
            .map(|(id, f)| (f.of.clone(), id.clone()))
            .collect()
    }
}

/// An attachment a copy carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileUse {
    pub attachment: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
}

/// What a copy of a note will be, before its files have ids ([`plan`]).
#[derive(Clone, Debug)]
pub struct Plan {
    title: String,
    icon: Option<String>,
    picture: Option<Picture>,
    gone: bool,
    text: String,
    edits: Vec<Edit>,
    files: Vec<FileUse>,
}

#[derive(Clone, Debug)]
struct Edit {
    start: usize,
    end: usize,
    with: Replacement,
    /// Where a Markdown link's label is: kept, with its own links
    /// rewritten (an image in a link, say).
    label: Option<(usize, usize)>,
}

#[derive(Clone, Debug)]
enum Replacement {
    Text(String),
    /// The label alone.
    Label,
    File {
        attachment: String,
        /// `.png`, or empty.
        ext: String,
        form: FileForm,
    },
}

#[derive(Clone, Debug)]
enum FileForm {
    Wiki {
        embed: bool,
        alias: Option<String>,
    },
    Markdown {
        embed: bool,
    },
    /// An HTML attribute's value, or a reference definition's address.
    Attribute,
}

impl Plan {
    /// The attachments the copy carries, each once.
    pub fn files(&self) -> &[FileUse] {
        &self.files
    }

    /// The copy, given the id of the file made of each attachment it
    /// carries (`None` if one lacks it).
    pub fn finish(
        &self,
        file_of: &BTreeMap<String, String>,
        published_at: i64,
    ) -> Option<PublicNote> {
        let text = self.render(0, self.text.len(), file_of)?;
        let mut files = BTreeMap::new();
        for f in &self.files {
            files.insert(
                file_of.get(&f.attachment)?.clone(),
                PublicFile {
                    name: f.name.clone(),
                    mime: f.mime.clone(),
                    size: f.size,
                    of: f.attachment.clone(),
                },
            );
        }
        Some(PublicNote {
            v: COPY_VERSION,
            title: self.title.clone(),
            icon: self.icon.clone(),
            picture: self.picture.clone(),
            text,
            files,
            gone: self.gone,
            published_at,
        })
    }
}

impl Plan {
    /// The text from `from` to `to`, rewritten: each edit in it replaced,
    /// those inside a replaced one only as part of its label (if in it),
    /// any reaching past `to` left out.
    fn render(&self, from: usize, to: usize, file_of: &BTreeMap<String, String>) -> Option<String> {
        let mut out = String::with_capacity(to.saturating_sub(from));
        let mut at = from;
        let first = self.edits.partition_point(|e| e.start < from);
        for e in &self.edits[first..] {
            if e.start >= to {
                break;
            }
            let fits = e.start >= at
                && e.end <= to
                && self.text.is_char_boundary(e.start)
                && self.text.is_char_boundary(e.end);
            if !fits {
                continue;
            }
            out.push_str(&self.text[at..e.start]);
            out.push_str(&self.replacement(e, file_of)?);
            at = e.end;
        }
        out.push_str(&self.text[at..to]);
        Some(out)
    }

    /// A Markdown link's label, its own links rewritten.
    fn label(&self, e: &Edit, file_of: &BTreeMap<String, String>) -> Option<String> {
        match e.label {
            Some((a, b)) if e.start < a && a <= b && b <= e.end => self.render(a, b, file_of),
            _ => Some(String::new()),
        }
    }

    fn replacement(&self, e: &Edit, file_of: &BTreeMap<String, String>) -> Option<String> {
        Some(match &e.with {
            Replacement::Text(t) => t.clone(),
            Replacement::Label => self.label(e, file_of)?,
            Replacement::File {
                attachment,
                ext,
                form,
            } => {
                let target = format!("{}{ext}", file_of.get(attachment)?);
                match form {
                    FileForm::Wiki { embed, alias } => format!(
                        "{}[[{target}{}]]",
                        if *embed { "!" } else { "" },
                        alias.as_ref().map(|a| format!("|{a}")).unwrap_or_default()
                    ),
                    FileForm::Markdown { embed } => format!(
                        "{}[{}]({target})",
                        if *embed { "!" } else { "" },
                        self.label(e, file_of)?
                    ),
                    FileForm::Attribute => target,
                }
            }
        })
    }
}

/// What the copy of the note `object_id` of `r` will be: `None` while the
/// note isn't there to copy (not a note, deleted for good, or some of it
/// waits for a key).
///
/// It carries the vault's files the note links to or embeds — unless the
/// note was ever shared on its own with someone who could edit it, as far
/// as `r`'s verified membership log goes back (or `r` has none): they
/// couldn't see those files, but may have linked them into the note to
/// have them published. Its links to files then read as their text.
pub fn plan(r: &VaultReplica, object_id: &str) -> Option<Plan> {
    let e = r.index.get(object_id)?;
    if e.kind != EntryKind::Note || e.purged.is_some() {
        return None;
    }
    let mut plan = Plan {
        title: e.title().to_string(),
        icon: e.icon.clone(),
        picture: e.picture.clone(),
        gone: e.trashed.is_some(),
        text: String::new(),
        edits: vec![],
        files: vec![],
    };
    if plan.gone {
        return Some(plan);
    }
    if !r.is_complete(object_id) {
        return None;
    }
    plan.text = r.note_text(object_id);
    let entries: Vec<Entry> = r
        .index
        .resolved_paths()
        .into_iter()
        .map(|(p, mut e)| {
            e.path = p;
            e
        })
        .collect();
    let from = entries
        .iter()
        .find(|x| x.id == object_id)
        .map(|x| x.path.clone())
        .unwrap_or(e.path);
    let resolver = Resolver::new(
        entries
            .iter()
            .map(|e| (e.id.clone(), e.path.clone()))
            .collect(),
    );
    let files_ok = r
        .authors
        .as_ref()
        .is_some_and(|a| !a.had_note_editors(object_id));
    let mut edits = Vec::new();
    let mut files: Vec<FileUse> = Vec::new();
    let mut use_file = |e: &Entry| -> (String, String) {
        if !files.iter().any(|f| f.attachment == e.id) {
            let name = paths::file_name(&e.path).to_string();
            files.push(FileUse {
                attachment: e.id.clone(),
                mime: e
                    .mime
                    .clone()
                    .unwrap_or_else(|| mime_for(&name).to_string()),
                size: e.size.unwrap_or(0),
                name,
            });
        }
        (e.id.clone(), extension(&e.path))
    };
    for link in markdown::analyze_with(&plan.text, true).links {
        // Where a Markdown link's label is (after `[` or `![`).
        let label = match (&link.kind, &link.alias) {
            (LinkKind::Markdown, Some(a)) => {
                let at = link.start + if link.embed { 2 } else { 1 };
                (plan.text.get(at..at + a.len()) == Some(a.as_str())).then_some((at, at + a.len()))
            }
            _ => None,
        };
        let found = if link.target.is_empty() {
            continue;
        } else if link.embed {
            find_embed(&entries, &link.target).or_else(|| find(&entries, &resolver, &link, &from))
        } else {
            find(&entries, &resolver, &link, &from)
        };
        let with = match found {
            Some(f) if f.kind == EntryKind::Attachment && files_ok => {
                let (attachment, ext) = use_file(f);
                let form =
                    match link.kind {
                        LinkKind::Wiki => FileForm::Wiki {
                            embed: link.embed,
                            alias: link.alias.clone().filter(|a| !a.is_empty()).or_else(|| {
                                (!link.embed).then(|| escape(paths::file_name(&f.path)))
                            }),
                        },
                        LinkKind::Markdown => FileForm::Markdown { embed: link.embed },
                    };
                Replacement::File {
                    attachment,
                    ext,
                    form,
                }
            }
            // A heading of the note itself.
            Some(f) if f.id == object_id && link.heading.is_some() && !link.embed => {
                let heading = link.heading.clone().unwrap_or_default();
                match link.kind {
                    LinkKind::Wiki => Replacement::Text(match &link.alias {
                        Some(a) => format!("[[#{heading}|{a}]]"),
                        None => format!("[[#{heading}]]"),
                    }),
                    LinkKind::Markdown => Replacement::Label,
                }
            }
            _ if link.kind == LinkKind::Markdown => Replacement::Label,
            found => Replacement::Text(shown(&link, found)),
        };
        edits.push(Edit {
            start: link.start,
            end: link.end,
            with,
            label,
        });
    }
    for (start, end, target, src) in html_targets(&plan.text) {
        let link = Link {
            kind: LinkKind::Markdown,
            target: target.clone(),
            heading: None,
            alias: None,
            embed: src,
            start,
            end,
        };
        let found = if src {
            find_embed(&entries, &target).or_else(|| find(&entries, &resolver, &link, &from))
        } else {
            find(&entries, &resolver, &link, &from)
        };
        let with = match found {
            Some(f) if f.kind == EntryKind::Attachment && files_ok => {
                let (attachment, ext) = use_file(f);
                Replacement::File {
                    attachment,
                    ext,
                    form: FileForm::Attribute,
                }
            }
            _ => Replacement::Text(String::new()),
        };
        edits.push(Edit {
            start,
            end,
            with,
            label: None,
        });
    }
    // Reference definitions (`[label]: path`), which [`markdown::analyze`]
    // doesn't list: a file's becomes its file's, any other an empty one.
    for (start, end, target) in definition_targets(&plan.text) {
        let link = Link {
            kind: LinkKind::Markdown,
            target: target.clone(),
            heading: None,
            alias: None,
            embed: false,
            start,
            end,
        };
        let found =
            find(&entries, &resolver, &link, &from).or_else(|| find_embed(&entries, &target));
        let with = match found {
            Some(f) if f.kind == EntryKind::Attachment && files_ok => {
                let (attachment, ext) = use_file(f);
                Replacement::File {
                    attachment,
                    ext,
                    form: FileForm::Attribute,
                }
            }
            _ => Replacement::Text("<>".to_string()),
        };
        edits.push(Edit {
            start,
            end,
            with,
            label: None,
        });
    }
    // Outer ones first: those inside them are rewritten as part of them.
    edits.sort_by_key(|e| (e.start, std::cmp::Reverse(e.end)));
    plan.edits = edits;
    plan.files = files;
    Some(plan)
}

/// What a link or embed of something the copy doesn't carry reads as: its
/// text — the alias (a Markdown link's label), else the name it finds or
/// names, without a folder.
fn shown(link: &Link, found: Option<&Entry>) -> String {
    match link.kind {
        // (Their label, rewritten as a part of the text: `Replacement::Label`.)
        LinkKind::Markdown => String::new(),
        LinkKind::Wiki => match &link.alias {
            Some(a) if !a.is_empty() && !link.embed => escape(a),
            _ => escape(match found {
                Some(e) => e.title(),
                None => {
                    let name = paths::file_name(&link.target);
                    if paths::is_drawing(name) {
                        paths::drawing_title(name)
                    } else {
                        paths::title(name)
                    }
                }
            }),
        },
    }
}

/// The entry a link finds, as the reading view resolves it.
fn find<'a>(
    entries: &'a [Entry],
    resolver: &Resolver,
    link: &Link,
    from: &str,
) -> Option<&'a Entry> {
    let id = resolver.resolve(link, from)?;
    entries.iter().find(|e| e.id == id)
}

/// The file or drawing an embed shows: by path, else by file name, the
/// shortest path winning (as the apps show embeds); Obsidian's `X.excalidraw`
/// as the drawing it became.
fn find_embed<'a>(entries: &'a [Entry], target: &str) -> Option<&'a Entry> {
    let t = target.trim().trim_start_matches("./").to_lowercase();
    let same = |path: &str, t: &str| {
        let p = path.to_lowercase();
        p == t || p.strip_suffix(".md") == Some(t)
    };
    let find = |t: &str, kinds: &[EntryKind]| {
        let ok = |e: &&Entry| kinds.contains(&e.kind);
        entries
            .iter()
            .filter(ok)
            .find(|e| same(&e.path, t))
            .or_else(|| {
                entries
                    .iter()
                    .filter(ok)
                    .filter(|e| same(paths::file_name(&e.path), paths::file_name(t)))
                    .min_by_key(|e| e.path.len())
            })
    };
    find(&t, &[EntryKind::Attachment, EntryKind::Drawing]).or_else(|| {
        let ours = paths::drawing_link_target(&t)?;
        find(&ours, &[EntryKind::Drawing])
    })
}

/// `.png` for `a/b.png`; empty without one.
fn extension(path: &str) -> String {
    match paths::file_name(path).rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => format!(".{ext}"),
        _ => String::new(),
    }
}

/// `s` as Markdown text: what could start syntax escaped.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(
            c,
            '\\' | '`'
                | '*'
                | '_'
                | '['
                | ']'
                | '('
                | ')'
                | '<'
                | '>'
                | '#'
                | '!'
                | '|'
                | '~'
                | '$'
                | '@'
                | '&'
                | '='
                | '^'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A file's type by its name, for files the index doesn't give one.
fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// `text` as read for links: front matter, fenced code and code spans
/// blanked out, byte for byte (lines and offsets kept). Indented lines are
/// read too: in a nested list they are the list's.
fn readable(text: &str) -> String {
    fn blank(out: &mut String, s: &str) {
        out.extend(s.bytes().map(|b| if b == b'\n' { '\n' } else { ' ' }));
    }
    let mut out = String::with_capacity(text.len());
    let body = markdown::frontmatter_len(text).unwrap_or(0);
    blank(&mut out, &text[..body]);
    let mut fence: Option<&str> = None;
    for raw in text[body..].split_inclusive('\n') {
        let line = raw.trim_end_matches(['\n', '\r']);
        let code = match fence {
            Some(f) => {
                if line.trim_start().starts_with(f) {
                    fence = None;
                }
                true
            }
            None => match markdown::is_fence(line) {
                Some(f) => {
                    fence = Some(f);
                    true
                }
                None => false,
            },
        };
        if code {
            blank(&mut out, line);
        } else {
            out.push_str(&markdown::mask_inline_code(line));
        }
        out.push_str(&raw[line.len()..]);
    }
    out
}

/// The internal addresses in the `src` and `href` attributes of the raw
/// HTML in `text` (a tag may span lines): each value's byte range, the
/// target (decoded, without a `#heading`) and whether it is a `src`.
fn html_targets(text: &str) -> Vec<(usize, usize, String, bool)> {
    let r = readable(text);
    let b = r.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<'
            && b.get(i + 1).is_some_and(u8::is_ascii_alphabetic)
            && let Some(len) = tag_len(&b[i..])
        {
            for (va, vb, src) in tag_addresses(&r[i..i + len]) {
                let raw_target = text[i + va..i + vb].trim();
                if !markdown::is_internal_target(raw_target) {
                    continue;
                }
                let decoded = markdown::percent_decode(raw_target);
                let target = decoded.split('#').next().unwrap_or("").to_string();
                if !target.is_empty() {
                    out.push((i + va, i + vb, target, src));
                }
            }
            i += len;
            continue;
        }
        i += 1;
    }
    out
}

/// The length of the tag at the start of `b` (`<…>`, quoted values may hold
/// `>`), if it ends before another `<` and within 8 KiB.
fn tag_len(b: &[u8]) -> Option<usize> {
    let mut j = 1;
    while j < b.len().min(8192) {
        match b[j] {
            b'>' => return Some(j + 1),
            b'<' => return None,
            b'=' => {
                j += 1;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if let Some(q @ (b'"' | b'\'')) = b.get(j).copied() {
                    let close = b[j + 1..].iter().position(|c| *c == q)?;
                    j += close + 2;
                    continue;
                }
            }
            _ => j += 1,
        }
    }
    None
}

/// Where a line's content starts after its container markers: block quotes
/// (`>`) and list items (`-`, `*`, `+`, `1.`, `1)`), with their spaces.
fn container_prefix(line: &str) -> usize {
    let b = line.as_bytes();
    let mut i = 0;
    loop {
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        let space = |k: usize| matches!(b.get(k), Some(b' ' | b'\t'));
        if b.get(i) == Some(&b'>') {
            i += 1;
            continue;
        }
        if matches!(b.get(i), Some(b'-' | b'*' | b'+')) && space(i + 1) {
            i += 2;
            continue;
        }
        let digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        if (1..=9).contains(&digits)
            && matches!(b.get(i + digits), Some(b'.' | b')'))
            && space(i + digits + 1)
        {
            i += digits + 2;
            continue;
        }
        return i;
    }
}

/// The internal destinations of the reference definitions in `text`
/// (`[label]: path "title"`, also in quotes and lists, the address on the
/// line or the next one; not footnotes): each destination's byte range
/// (with its `<…>`) and its target (decoded, without a `#heading`).
fn definition_targets(text: &str) -> Vec<(usize, usize, String)> {
    let r = readable(text);
    let lines: Vec<(usize, &str)> = r
        .split_inclusive('\n')
        .scan(0, |at, raw| {
            let start = *at;
            *at += raw.len();
            Some((start, raw.trim_end_matches(['\n', '\r'])))
        })
        .collect();
    let mut out = vec![];
    for (n, (line_off, line)) in lines.iter().enumerate() {
        let p = container_prefix(line);
        let rest = &line[p..];
        if !rest.starts_with('[') || rest.starts_with("[^") {
            continue;
        }
        let Some(close) = rest.find("]:") else {
            continue;
        };
        if close < 2 || rest[1..close].contains(['[', ']']) {
            continue;
        }
        // The address: on this line, else at the start of the next.
        let after = p + close + 2;
        let tail = &line[after..];
        let (at, dest) = if tail.trim().is_empty() {
            let Some((next_off, next)) = lines.get(n + 1) else {
                continue;
            };
            let q = container_prefix(next);
            (next_off + q, &next[q..])
        } else {
            let skip = tail.len() - tail.trim_start().len();
            (line_off + after + skip, &tail[skip..])
        };
        let len = if dest.starts_with('<') {
            match dest.find('>') {
                Some(i) => i + 1,
                None => continue,
            }
        } else {
            dest.find([' ', '\t']).unwrap_or(dest.len())
        };
        if len == 0 {
            continue;
        }
        let raw_target = text[at..at + len]
            .trim_start_matches('<')
            .trim_end_matches('>');
        if !markdown::is_internal_target(raw_target) {
            continue;
        }
        let decoded = markdown::percent_decode(raw_target);
        let target = decoded.split('#').next().unwrap_or("").to_string();
        if !target.is_empty() {
            out.push((at, at + len, target));
        }
    }
    out
}

/// In one HTML tag (`<img src="…" …>`): the byte range of each `src` and
/// `href` attribute's value, and whether it is a `src`.
fn tag_addresses(tag: &str) -> Vec<(usize, usize, bool)> {
    let b = tag.as_bytes();
    let mut out = vec![];
    if b.len() < 2 || b[0] != b'<' || !b[1].is_ascii_alphabetic() {
        return out;
    }
    let mut i = 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-') {
        i += 1;
    }
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < b.len()
            && !matches!(
                b[i],
                b' ' | b'\t' | b'\n' | b'=' | b'>' | b'/' | b'"' | b'\''
            )
        {
            i += 1;
        }
        if i == name_start {
            // `/`, `>` or a stray quote: past them, or done.
            if i < b.len() && b[i] != b'>' {
                i += 1;
                continue;
            }
            return out;
        }
        let name = tag[name_start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let (va, vb) = match b.get(i) {
            Some(q @ (b'"' | b'\'')) => {
                let Some(close) = b[i + 1..].iter().position(|c| c == q) else {
                    return out;
                };
                let r = (i + 1, i + 1 + close);
                i = i + 1 + close + 1;
                r
            }
            Some(_) => {
                let start = i;
                while i < b.len() && !matches!(b[i], b' ' | b'\t' | b'\n' | b'>') {
                    i += 1;
                }
                (start, i)
            }
            None => return out,
        };
        if name == "src" || name == "href" {
            out.push((va, vb, name == "src"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::VaultMeta;
    use crate::keys::{VaultKey, VaultKeyring};
    use crate::protocol::Role;

    const N: EntryKind = EntryKind::Note;
    const A: EntryKind = EntryKind::Attachment;
    const D: EntryKind = EntryKind::Drawing;

    fn account() -> AccountSecret {
        AccountSecret::generate()
    }

    fn sample() -> PublicNote {
        PublicNote {
            v: COPY_VERSION,
            title: "Plans".into(),
            icon: Some("🌱".into()),
            picture: None,
            text: "# Plans\n\nHello".into(),
            files: BTreeMap::new(),
            gone: false,
            published_at: 1,
        }
    }

    #[test]
    fn the_id_is_derived_from_the_public_key() {
        let k = LinkKeys::generate();
        assert_eq!(k.id(), link_id(&k.verify_key()));
        assert!(valid_link_id(&k.id()));
        assert_ne!(k.id(), LinkKeys::generate().id());
    }

    #[test]
    fn the_envelope_opens_only_for_its_person_note_and_link() {
        let (a, other) = (account(), account());
        let k = LinkKeys::generate();
        let id = k.id();
        let env = k.seal(&a, "u", "v", "o");
        let back = LinkKeys::open(&a, "u", "v", "o", &id, &env).unwrap();
        assert_eq!(back.fragment(), k.fragment());
        assert_eq!(back.verify_key(), k.verify_key());
        for (acc, u, v, o, i) in [
            (&other, "u", "v", "o", id.as_str()),
            (&a, "x", "v", "o", id.as_str()),
            (&a, "u", "x", "o", id.as_str()),
            (&a, "u", "v", "x", id.as_str()),
            (&a, "u", "v", "o", "00000000000000000000000000000000"),
        ] {
            assert_eq!(
                LinkKeys::open(acc, u, v, o, i, &env).unwrap_err(),
                PublicError::Decrypt
            );
        }
    }

    #[test]
    fn a_reader_opens_a_copy_and_its_files() {
        let k = LinkKeys::generate();
        let (fid, fct) = k.seal_file(b"picture bytes");
        assert_eq!(fid, file_id(&fct));
        assert!(valid_file_id(&fid));
        let mut note = sample();
        note.files.insert(
            fid.clone(),
            PublicFile {
                name: "a.png".into(),
                mime: "image/png".into(),
                size: 13,
                of: "att".into(),
            },
        );
        let sealed = k.seal_copy(&note);
        let (id, fragment) = parse_address(&k.address("https://n.example/")).unwrap();
        assert_eq!(id, k.id());
        let r = Reader::new(&id, &fragment.unwrap()).unwrap();
        let got = r
            .open_copy(&k.verify_key(), &sealed.copy, &sealed.signature)
            .unwrap();
        assert_eq!(got, note);
        assert_eq!(r.open_file(&fid, &fct).unwrap(), b"picture bytes");
    }

    #[test]
    fn nobody_but_the_links_keys_makes_a_copy_it_shows() {
        let k = LinkKeys::generate();
        let r = k.reader();
        let good = k.seal_copy(&sample());
        // Someone with only the link (the read key) signs with a key of
        // their own: its id isn't the link's.
        let forger = LinkKeys {
            read: k.read,
            sign: crypto::random_bytes(),
        };
        let forged = forger.seal_copy(&sample());
        assert_eq!(
            r.open_copy(&forger.verify_key(), &forged.copy, &forged.signature)
                .unwrap_err(),
            PublicError::WrongKey
        );
        // …nor with the link's public key.
        assert_eq!(
            r.open_copy(&k.verify_key(), &forged.copy, &forged.signature)
                .unwrap_err(),
            PublicError::Signature
        );
        // A copy changed, or another link's copy, doesn't check out.
        let mut changed = good.copy.clone();
        let last = changed.len() - 1;
        changed[last] ^= 1;
        assert_eq!(
            r.open_copy(&k.verify_key(), &changed, &good.signature)
                .unwrap_err(),
            PublicError::Signature
        );
        let other = LinkKeys::generate();
        let theirs = other.seal_copy(&sample());
        assert_eq!(
            r.open_copy(&other.verify_key(), &theirs.copy, &theirs.signature)
                .unwrap_err(),
            PublicError::WrongKey
        );
        // The right signature, the wrong read key.
        let wrong = Reader::new(&k.id(), &LinkKeys::generate().fragment()).unwrap();
        assert_eq!(
            wrong
                .open_copy(&k.verify_key(), &good.copy, &good.signature)
                .unwrap_err(),
            PublicError::Decrypt
        );
        assert!(verify_copy(&k.id(), &k.verify_key(), &good.copy, &good.signature).is_ok());
    }

    #[test]
    fn files_are_checked_against_their_ids() {
        let k = LinkKeys::generate();
        let r = k.reader();
        let (a, act) = k.seal_file(b"one");
        let (b, bct) = k.seal_file(b"one");
        // Two encryptions of the same file are two files.
        assert_ne!(a, b);
        assert_eq!(r.open_file(&a, &bct).unwrap_err(), PublicError::File);
        let mut t = act.clone();
        t[40] ^= 1;
        assert_eq!(r.open_file(&a, &t).unwrap_err(), PublicError::File);
        // Another link's file, named by its own hash.
        let (c, cct) = LinkKeys::generate().seal_file(b"one");
        assert_eq!(r.open_file(&c, &cct).unwrap_err(), PublicError::File);
        assert_eq!(r.open_file(&a, &act).unwrap(), b"one");
    }

    #[test]
    fn newer_copies_are_refused_and_bad_icons_dropped() {
        let k = LinkKeys::generate();
        let mut n = sample();
        n.v = COPY_VERSION + 1;
        let s = k.seal_copy(&n);
        assert_eq!(
            k.reader()
                .open_copy(&k.verify_key(), &s.copy, &s.signature)
                .unwrap_err(),
            PublicError::Version(COPY_VERSION + 1)
        );
        let mut n = sample();
        n.icon = Some("x".repeat(100));
        let s = k.seal_copy(&n);
        let got = k
            .reader()
            .open_copy(&k.verify_key(), &s.copy, &s.signature)
            .unwrap();
        assert_eq!(got.icon, None);
    }

    #[test]
    fn addresses() {
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_address(&format!("https://x.example/p/{id}#abc")),
            Some((id.to_string(), Some("abc".to_string())))
        );
        assert_eq!(
            parse_address(&format!(" /p/{id}/ ")),
            Some((id.to_string(), None))
        );
        assert_eq!(parse_address(id), Some((id.to_string(), None)));
        assert_eq!(parse_address("https://x.example/p/nothex#a"), None);
        assert_eq!(parse_address(&id.to_uppercase()), None);
        assert!(Reader::new(id, "too short").is_err());
    }

    fn vault(entries: &[(&str, &str, EntryKind, &str)]) -> VaultReplica {
        let mut ring = VaultKeyring::new("v");
        ring.insert(1, VaultKey::generate());
        let mut r = VaultReplica::new("v", Role::Owner, ring, VaultMeta::named("V"));
        r.authors = Some(crate::memberlog::Authors::for_tests("v", &[]));
        for (id, path, kind, text) in entries {
            if *kind == A {
                r.index
                    .create_with(id, path, *kind, 1, Some(text.len() as u64), None);
            } else {
                r.index.create(id, path, *kind, 1);
            }
            if *kind == N {
                r.notes.entry(id.to_string()).or_default().set_text(text);
            }
        }
        r
    }

    fn ids(plan: &Plan) -> BTreeMap<String, String> {
        plan.files()
            .iter()
            .map(|f| (f.attachment.clone(), format!("F{}", f.attachment)))
            .collect()
    }

    #[test]
    fn links_are_rewritten_so_no_folder_or_other_name_is_left() {
        let text = "# Plan\n\
            ![[photo.png]] and ![[Work/attachments/report.pdf|the report]]\n\
            [[report.pdf]] [budget](../Money/attachments/budget%20v2.xlsx)\n\
            ![alt text](attachments/photo.png)\n\
            See [[Secret/Acquisitions/TargetCo]] and [[TargetCo|the target]] and [ctx](../Secret/Acquisitions/TargetCo.md).\n\
            ![[Sketch.drawing]] ![[Missing note]] [[Folder/Missing]]\n\
            Jump to [[#Later]] or [[Plan#Later|later]].\n\
            <img src=\"attachments/photo.png\" width=\"40\"> <a href=\"../Secret/Acquisitions/TargetCo.md\">x</a>\n\
            Web: [site](https://example.com) `[[Code/Stays]]`\n\
            ```\n[[Fenced/Stays]]\n```\n";
        let r = vault(&[
            ("n", "Work/Plan.md", N, text),
            ("p", "Work/attachments/photo.png", A, "12345"),
            ("q", "Work/attachments/report.pdf", A, "123"),
            ("b", "Money/attachments/budget v2.xlsx", A, "1"),
            ("t", "Secret/Acquisitions/TargetCo.md", N, "secret"),
            ("d", "Work/Sketch.drawing", D, ""),
        ]);
        let plan = plan(&r, "n").unwrap();
        let files: Vec<&str> = plan.files().iter().map(|f| f.attachment.as_str()).collect();
        assert_eq!(files, ["p", "q", "b"]);
        let copy = plan.finish(&ids(&plan), 5).unwrap();
        assert_eq!(
            copy.text,
            "# Plan\n\
            ![[Fp.png]] and ![[Fq.pdf|the report]]\n\
            [[Fq.pdf|report.pdf]] [budget](Fb.xlsx)\n\
            ![alt text](Fp.png)\n\
            See TargetCo and the target and ctx.\n\
            Sketch Missing note Missing\n\
            Jump to [[#Later]] or [[#Later|later]].\n\
            <img src=\"Fp.png\" width=\"40\"> <a href=\"\">x</a>\n\
            Web: [site](https://example.com) `[[Code/Stays]]`\n\
            ```\n[[Fenced/Stays]]\n```\n"
        );
        for leak in ["Secret", "Acquisitions", "Money", "Work/"] {
            let outside_code = copy.text.replace("`[[Code/Stays]]`", "");
            assert!(!outside_code.contains(leak), "{leak} left in the copy");
        }
        assert_eq!(copy.title, "Plan");
        assert_eq!(copy.files["Fp"].name, "photo.png");
        assert_eq!(copy.files["Fp"].mime, "image/png");
        assert_eq!(copy.files["Fp"].size, 5);
        assert_eq!(copy.files["Fb"].of, "b");
        assert_eq!(copy.file_for("Fp.png"), Some("Fp"));
        assert_eq!(copy.file_for("Fq"), Some("Fq"));
        assert_eq!(copy.file_for("photo.png"), None);
        assert_eq!(copy.files_by_attachment()["q"], "Fq");
        // Without a file's id there is no copy yet.
        let mut partial = ids(&plan);
        partial.remove("b");
        assert!(plan.finish(&partial, 5).is_none());
    }

    #[test]
    fn reference_definitions_lose_their_private_destinations() {
        let text = "[Details][private] and ![pic][p]\n\n\
            [private]: ../Confidential/Acquisition.md \"Title\"\n\
            [p]: <attachments/photo.png>\n\
            [web]: https://example.com\n\
            [^1]: A footnote: Confidential/x.md\n";
        let r = vault(&[
            ("n", "Work/Plan.md", N, text),
            ("p", "Work/attachments/photo.png", A, "12345"),
            ("t", "Confidential/Acquisition.md", N, "secret"),
        ]);
        let plan = plan(&r, "n").unwrap();
        let copy = plan.finish(&ids(&plan), 0).unwrap();
        assert_eq!(
            copy.text,
            "[Details][private] and ![pic][p]\n\n\
            [private]: <> \"Title\"\n\
            [p]: Fp.png\n\
            [web]: https://example.com\n\
            [^1]: A footnote: Confidential/x.md\n"
        );
    }

    #[test]
    fn addresses_across_lines_in_quotes_and_lists_are_rewritten_too() {
        let text = "[details][d] [quoted][q] [listed][l]\n\n\
            [d]:\n  ../Private/Acquisition.md\n\n\
            > [q]: ../Private/Acquisition.md\n\n\
            - [l]: <../Private/Acquisition.md>\n\n\
            <a\nhref=\"../Private/Acquisition.md\">x</a> <img class=x\n  src='photo.png'>\n\n\
            - one\n    - [[Private/Acquisition]] nested\n";
        let r = vault(&[
            ("n", "Plan.md", N, text),
            ("p", "photo.png", A, "12345"),
            ("t", "Private/Acquisition.md", N, "secret"),
        ]);
        let plan = plan(&r, "n").unwrap();
        let copy = plan.finish(&ids(&plan), 0).unwrap();
        assert!(!copy.text.contains("Private"), "{}", copy.text);
        assert!(copy.text.contains("[d]:\n  <>"), "{}", copy.text);
        assert!(copy.text.contains("<a\nhref=\"\">x</a>"), "{}", copy.text);
        assert!(copy.text.contains("src='Fp.png'"), "{}", copy.text);
        assert!(
            copy.text.contains("    - Acquisition nested"),
            "{}",
            copy.text
        );
    }

    #[test]
    fn destinations_with_parentheses_leave_nothing_behind() {
        let text = "[benefits](../Archive/(old)/Secret/Payroll.md) and [x](Archive/\\(old/Secret/Payroll.md)\n";
        let r = vault(&[
            ("n", "Work/Plan.md", N, text),
            ("t", "Archive/(old)/Secret/Payroll.md", N, "secret"),
        ]);
        let copy = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
        assert_eq!(copy.text, "benefits and x\n");
    }

    #[test]
    fn links_inside_a_links_label_are_rewritten_with_it() {
        let text = "[<img src=\"photo.png\">](Other.md) [![](photo.png)](Other.md) \
            [see <a href=\"Other.md\">x</a>](report.pdf)";
        let r = vault(&[
            ("n", "Plan.md", N, text),
            ("p", "photo.png", A, "12345"),
            ("q", "report.pdf", A, "1"),
            ("o", "Other.md", N, "other"),
        ]);
        let plan = plan(&r, "n").unwrap();
        // (It used to panic here.)
        let copy = plan.finish(&ids(&plan), 0).unwrap();
        assert!(
            copy.text.starts_with("<img src=\"Fp.png\"> "),
            "{}",
            copy.text
        );
        assert!(
            copy.text.ends_with("[see <a href=\"\">x</a>](Fq.pdf)"),
            "{}",
            copy.text
        );
        assert!(!copy.text.contains("Other.md"), "{}", copy.text);
    }

    #[test]
    fn a_note_once_shared_with_an_outside_editor_carries_no_files() {
        let text = "![[photo.png]] [[Payroll.csv|pay]] <img src=\"photo.png\">\n\n[p]: photo.png\n";
        let mut r = vault(&[
            ("n", "Plan.md", N, text),
            ("p", "photo.png", A, "12345"),
            ("s", "Payroll.csv", A, "1"),
        ]);
        let with_files = plan(&r, "n").unwrap();
        assert_eq!(with_files.files().len(), 2);
        // Someone outside the vault could once edit it.
        r.authors = Some(crate::memberlog::Authors::for_tests(
            "v",
            &[("n", "mallory")],
        ));
        let plan = plan(&r, "n").unwrap();
        assert!(plan.files().is_empty());
        let copy = plan.finish(&BTreeMap::new(), 0).unwrap();
        assert_eq!(copy.text, "photo.png pay <img src=\"\">\n\n[p]: <>\n");
        // Another note of the vault, never shared so, still does.
        r.authors = Some(crate::memberlog::Authors::for_tests(
            "v",
            &[("other", "mallory")],
        ));
        assert_eq!(super::plan(&r, "n").unwrap().files().len(), 2);
        // Without a verified log, no files either.
        r.authors = None;
        assert!(super::plan(&r, "n").unwrap().files().is_empty());
    }

    #[test]
    fn names_shown_instead_of_links_are_text() {
        let r = vault(&[(
            "n",
            "Plan.md",
            N,
            "[[A*b*_c_]] [[x|*bold* <b>x</b> @2026-01-01]]",
        )]);
        let copy = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
        assert_eq!(
            copy.text,
            "A\\*b\\*\\_c\\_ \\*bold\\* \\<b\\>x\\</b\\> \\@2026-01-01"
        );
    }

    #[test]
    fn a_note_in_the_trash_is_gone_and_only_notes_have_copies() {
        let r = vault(&[
            ("n", "Plan.md", N, "secret text"),
            ("d", "Sketch.drawing", D, ""),
        ]);
        r.index.set_icon("n", Some("🌱"));
        let live = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
        assert_eq!(live.icon.as_deref(), Some("🌱"));
        r.index.trash("n", 2);
        let gone = plan(&r, "n").unwrap().finish(&BTreeMap::new(), 0).unwrap();
        assert!(gone.gone);
        assert!(gone.text.is_empty() && gone.files.is_empty());
        assert!(!gone.same_as(&live));
        assert!(plan(&r, "d").is_none());
        assert!(plan(&r, "missing").is_none());
    }

    #[test]
    fn same_as_ignores_when_it_was_put_up() {
        let a = sample();
        let mut b = sample();
        b.published_at = 99;
        assert!(a.same_as(&b));
        b.text.push('!');
        assert!(!a.same_as(&b));
    }

    #[test]
    fn tag_addresses_finds_src_and_href_only() {
        let tag = r#"<img alt='a "b"' SRC="x.png" data-src=y href=z.pdf>"#;
        let got: Vec<(&str, bool)> = tag_addresses(tag)
            .into_iter()
            .map(|(a, b, s)| (&tag[a..b], s))
            .collect();
        assert_eq!(got, [("x.png", true), ("z.pdf", false)]);
        assert!(tag_addresses("<a href>").is_empty());
        assert!(tag_addresses("< not a tag").is_empty());
    }
}
