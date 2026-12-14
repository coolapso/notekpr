//! A note's attachments: where files added to it go, how it links to them,
//! and what goes along when notes move within their vault.
//!
//! Files added to a note (or drawing) go to `attachments/` in its folder
//! ([`folder_for`]; `attachments/` at the top for one there), each under a
//! name no other file of the vault has ([`new_path`]): a link by name
//! (`![[photo.png]]`) finds it, here and in Obsidian, which resolves links
//! the same way. The quick notes are flat: the apps keep their files at
//! the top.
//!
//! Moving a note or drawing, or moving or renaming a folder ([`along`]),
//! takes along the attachments only what moves uses — links to, embeds,
//! shows as a picture — wherever they are: to `attachments/` in the folder
//! it ends up in, or, from beside it, to beside it again. Files something
//! staying behind uses too stay where they are.
//! Links keep finding what they found: a wiki link that would find
//! something else after the move (another file with the same name), or
//! nothing, is rewritten — to the name, else the path ([`link_target`]).
//! Markdown links stay as written.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::doc::{Entry, EntryKind};
use crate::engine::VaultReplica;
use crate::markdown::{self, Link, LinkKind, Resolver};
use crate::paths;
use crate::pictures;

/// The name of the folder a note's files go in.
pub const FOLDER: &str = "attachments";

/// The folder files added to the note (or drawing) at `path` go to.
pub fn folder_for(path: &str) -> String {
    paths::join(paths::parent(path), FOLDER)
}

/// The path for a new file `name` in `folder`: that name, else a free one
/// (`photo 2.png`), so that no other entry of the vault (`taken`, their
/// paths) has its path or its name, in any case.
pub fn new_path<'a>(folder: &str, name: &str, taken: impl IntoIterator<Item = &'a str>) -> String {
    let mut paths_taken = HashSet::new();
    let mut names = HashSet::new();
    for p in taken {
        let p = p.to_lowercase();
        names.insert(paths::file_name(&p).to_string());
        paths_taken.insert(p);
    }
    paths::unique(&paths::join(folder, name), |p| {
        let p = p.to_lowercase();
        names.contains(paths::file_name(&p)) || paths_taken.contains(&p)
    })
}

/// The shortest wiki link target that finds the entry `id` at `path` from
/// the note at `from`, among `links`: its name (a note's without `.md`),
/// else its path.
pub fn link_target(links: &Resolver, id: &str, path: &str, from: &str) -> String {
    let full = if paths::is_note(path) {
        &path[..path.len() - 3]
    } else {
        path
    };
    let name = paths::file_name(full);
    let link = Link {
        kind: LinkKind::Wiki,
        target: name.to_string(),
        heading: None,
        alias: None,
        embed: false,
        start: 0,
        end: 0,
    };
    if links.resolve(&link, from) == Some(id) {
        name.to_string()
    } else {
        full.to_string()
    }
}

/// A move within a vault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Move {
    /// A note, drawing or file (by id) to this path.
    Entry { id: String, to: String },
    /// A folder, with everything in it, to this path.
    Folder { from: String, to: String },
}

/// What else a move changes, from [`along`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Along {
    /// The attachments that go along: id and new path.
    pub files: Vec<(String, String)>,
    /// The notes whose links are rewritten to keep finding what they
    /// found: id and new text.
    pub texts: Vec<(String, String)>,
}

/// The deepest folder holding all of `paths`.
fn common_folder<'a>(mut paths: impl Iterator<Item = &'a str>) -> String {
    let Some(first) = paths.next() else {
        return String::new();
    };
    let mut common: Vec<&str> = match paths::parent(first) {
        "" => vec![],
        f => f.split('/').collect(),
    };
    for p in paths {
        let segs: Vec<&str> = match paths::parent(p) {
            "" => vec![],
            f => f.split('/').collect(),
        };
        let same = common.iter().zip(&segs).take_while(|(a, b)| a == b).count();
        common.truncate(same);
    }
    common.join("/")
}

/// What moving `m` in `r` changes besides it: the attachments that go
/// along, and the links rewritten to keep finding what they found (only
/// links to entries `keep_links_to` says, links to files that go along
/// always). Worked out before the move, applied with it. Where a note or
/// drawing staying behind may use a file but can't tell yet (some of it
/// waits for a key), no file goes along.
pub fn along(r: &VaultReplica, m: &Move, keep_links_to: impl Fn(&Entry) -> bool) -> Along {
    let entries: Vec<Entry> = r
        .index
        .resolved_paths()
        .into_iter()
        .map(|(p, mut e)| {
            e.path = p;
            e
        })
        .collect();
    let by_id: HashMap<&str, &Entry> = entries.iter().map(|e| (e.id.as_str(), e)).collect();
    // Where what moves goes.
    let mut new_path: HashMap<String, String> = match m {
        Move::Entry { id, to } => by_id
            .get(id.as_str())
            .filter(|e| &e.path != to)
            .map(|e| (e.id.clone(), to.clone()))
            .into_iter()
            .collect(),
        Move::Folder { from, to } if !from.is_empty() && from != to => entries
            .iter()
            .filter(|e| &e.path == from || paths::is_within(&e.path, from))
            .map(|e| (e.id.clone(), format!("{to}{}", &e.path[from.len()..])))
            .collect(),
        Move::Folder { .. } => HashMap::new(),
    };
    if new_path.is_empty() {
        return Along::default();
    }
    let before = Resolver::new(
        entries
            .iter()
            .filter(|e| e.kind != EntryKind::Folder)
            .map(|e| (e.id.clone(), e.path.clone()))
            .collect(),
    );
    // Who uses each file: the notes linking to it, the drawings showing it.
    // (Some of a note's or drawing's content waiting for a key: unsure.)
    let mut users: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unsure = false;
    for e in &entries {
        if !matches!(e.kind, EntryKind::Note | EntryKind::Drawing) {
            continue;
        }
        unsure |= !r.is_complete(&e.id);
        if e.kind == EntryKind::Note {
            for f in markdown::linked_ids(&r.note_text(&e.id), &e.path, &before) {
                users.entry(f).or_default().insert(e.id.clone());
            }
        } else if let Some(doc) = r.notes.get(&e.id) {
            for f in doc.drawing().files().values() {
                if let Some(f) = pictures::attachment_of(f) {
                    users.entry(f.to_string()).or_default().insert(e.id.clone());
                }
            }
        }
    }
    // The files only what moves uses go along.
    let mut going: Vec<(&Entry, String)> = Vec::new();
    if !unsure {
        for (file, used_by) in &users {
            let Some(f) = by_id.get(file.as_str()) else {
                continue;
            };
            if f.kind != EntryKind::Attachment
                || new_path.contains_key(file)
                || !used_by.iter().all(|u| new_path.contains_key(u))
            {
                continue;
            }
            let from = common_folder(used_by.iter().map(|u| by_id[u.as_str()].path.as_str()));
            let to = common_folder(used_by.iter().map(|u| new_path[u].as_str()));
            if from == to {
                continue;
            }
            let dir = if paths::parent(&f.path) == from {
                to
            } else {
                paths::join(&to, FOLDER)
            };
            let dest = paths::join(&dir, paths::file_name(&f.path));
            if dest != f.path {
                going.push((f, dest));
            }
        }
    }
    // Under a free name where theirs is taken there.
    let mut taken: HashSet<String> = entries
        .iter()
        .map(|e| new_path.get(&e.id).unwrap_or(&e.path).to_lowercase())
        .collect();
    going.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    let mut files = Vec::new();
    for (f, dest) in going {
        taken.remove(&f.path.to_lowercase());
        let dest = paths::unique(&dest, |p| taken.contains(&p.to_lowercase()));
        taken.insert(dest.to_lowercase());
        new_path.insert(f.id.clone(), dest.clone());
        files.push((f.id.clone(), dest));
    }
    // Links that would find something else, or nothing, find it again.
    let after = Resolver::new(
        entries
            .iter()
            .filter(|e| e.kind != EntryKind::Folder)
            .map(|e| (e.id.clone(), new_path.get(&e.id).unwrap_or(&e.path).clone()))
            .collect(),
    );
    let went: HashSet<&str> = files.iter().map(|(id, _)| id.as_str()).collect();
    let mut texts = Vec::new();
    for e in entries.iter().filter(|e| e.kind == EntryKind::Note) {
        let at = new_path.get(&e.id).unwrap_or(&e.path);
        let text = r.note_text(&e.id);
        let rewritten = markdown::rewrite_links_with(&text, |l| {
            if l.kind != LinkKind::Wiki {
                return None;
            }
            let found = before.resolve(l, &e.path)?;
            if after.resolve(l, at) == Some(found) {
                return None;
            }
            let target = by_id.get(found)?;
            if !went.contains(found) && !keep_links_to(target) {
                return None;
            }
            let path = new_path.get(found).unwrap_or(&target.path);
            Some(link_target(&after, found, path, at))
        });
        if let Some(t) = rewritten {
            texts.push((e.id.clone(), t));
        }
    }
    Along { files, texts }
}

#[cfg(test)]
mod tests;
