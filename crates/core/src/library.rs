//! Saved shapes — Excalidraw's library: items (groups of elements) saved
//! from one drawing to drop into any other, the same in every app.
//!
//! They are the person's own and live in their Personal storage (the quick
//! notes' vault, [`crate::quick`]), in its index document: a root map
//! `library` beside the entries' `files`, item id → the item as JSON, as
//! Excalidraw has it without the id (`status`, `created`, `name`,
//! `elements`; [`notekpr_draw::library`]). So they are encrypted with that
//! vault's key, synced and merged like the index — two devices adding
//! items at once keep both —, takes no drawing's place, and the server
//! learns nothing it didn't (index updates are opaque to it). Releases
//! before it keep the map in what they encode without reading it.
//!
//! An item is one value: unlike a note's text it can't be spread over
//! several updates, so one larger than an update may carry is refused
//! ([`LibraryError::TooLarge`]) rather than queued for a server that would
//! refuse it. Items hold elements only, not pictures (Excalidraw's rule:
//! [`notekpr_draw::library::refusal`]).

use notekpr_draw::library::{is_duplicate, item_json, read_item, sort};
use notekpr_draw::restore::Ids;

use crate::doc::IndexDoc;

pub use notekpr_draw::file::LibraryItem;

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum LibraryError {
    /// Larger than one update may carry (`budget`: the most it may).
    #[error(
        "this library item is too large ({}): an item may take at most {} on this server",
        size_text(*.bytes),
        size_text(*.budget)
    )]
    TooLarge { bytes: usize, budget: usize },
    /// No item has this id, nor one starting so ([`find`]).
    #[error("no saved shape '{0}'")]
    NotFound(String),
    /// Several items' ids start so ([`find`]).
    #[error("'{0}' is the start of several saved shapes' ids: give more of it")]
    Ambiguous(String),
}

/// "820 KB", "1.5 MB".
fn size_text(bytes: usize) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1024.0 {
        format!("{} KB", kb.ceil())
    } else {
        format!("{:.1} MB", kb / 1024.0)
    }
}

/// The library's items, newest first. Items that can't be read (a newer
/// release's, or broken) are left out.
pub fn items(index: &IndexDoc) -> Vec<LibraryItem> {
    let mut ids = Ids::new(1);
    let mut out: Vec<LibraryItem> = index
        .library_entries()
        .into_iter()
        .filter_map(|(id, json)| {
            let v: serde_json::Value = serde_json::from_str(&json).ok()?;
            read_item(&v, Some(&id), 0.0, &mut ids)
        })
        .collect();
    sort(&mut out);
    out
}

/// Add `item` (or replace the one with its id), unless it is larger than
/// `budget` bytes: what one local change may carry (`Limits::edit_budget`
/// in `notekpr_sync`).
pub fn add(
    index: &IndexDoc,
    item: &LibraryItem,
    budget: usize,
) -> Result<Option<Vec<u8>>, LibraryError> {
    let json = item_json(item).to_string();
    if json.len() > budget {
        return Err(LibraryError::TooLarge {
            bytes: json.len(),
            budget,
        });
    }
    Ok(index.put_library_entry(&item.id, &json))
}

/// Remove items by id.
pub fn remove<'a>(index: &IndexDoc, ids: impl IntoIterator<Item = &'a str>) -> Option<Vec<u8>> {
    index.remove_library_entries(ids)
}

/// Name the item kept under `id` (`None`, or only spaces: no name), on
/// one line. `Ok(None)`: it has that name already.
pub fn rename(
    index: &IndexDoc,
    id: &str,
    name: Option<&str>,
    budget: usize,
) -> Result<Option<Vec<u8>>, LibraryError> {
    let mut item = items(index)
        .into_iter()
        .find(|i| i.id == id)
        .ok_or_else(|| LibraryError::NotFound(id.to_string()))?;
    let name = name
        .map(|n| n.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|n| !n.is_empty());
    if item.name == name {
        return Ok(None);
    }
    item.name = name;
    add(index, &item, budget)
}

/// The items `refs` name — each an item's id, or the start of one (as
/// `notekpr shapes ls` shows the first 8 characters) — each once, in
/// `items`' order. A whole id wins over the start of a longer one.
pub fn find<'a, S: AsRef<str>>(
    items: &'a [LibraryItem],
    refs: &[S],
) -> Result<Vec<&'a LibraryItem>, LibraryError> {
    let mut wanted = std::collections::HashSet::new();
    for r in refs {
        let r = r.as_ref();
        if let Some(i) = items.iter().find(|i| i.id == r) {
            wanted.insert(i.id.as_str());
            continue;
        }
        let mut starting = items
            .iter()
            .filter(|i| !r.is_empty() && i.id.starts_with(r));
        match (starting.next(), starting.next()) {
            (Some(i), None) => {
                wanted.insert(i.id.as_str());
            }
            (Some(_), Some(_)) => return Err(LibraryError::Ambiguous(r.to_string())),
            (None, _) => return Err(LibraryError::NotFound(r.to_string())),
        }
    }
    Ok(items
        .iter()
        .filter(|i| wanted.contains(i.id.as_str()))
        .collect())
}

/// What [`import`] did.
#[derive(Debug, Default)]
pub struct Imported {
    /// One per item added, in order.
    pub updates: Vec<Vec<u8>>,
    pub added: usize,
    /// Items the library has already (the same elements), left out.
    pub already: usize,
    /// Items too large to keep ([`LibraryError::TooLarge`]), left out.
    pub too_large: usize,
}

/// Add items (from an `.excalidrawlib` file): those the library has already
/// are left out (`mergeLibraryItems`), as are those too large to keep.
pub fn import(index: &IndexDoc, new: Vec<LibraryItem>, budget: usize) -> Imported {
    let mut have = items(index);
    let mut out = Imported::default();
    for item in new {
        if is_duplicate(&have, &item) {
            out.already += 1;
            continue;
        }
        match add(index, &item, budget) {
            Ok(u) => {
                out.updates.extend(u);
                out.added += 1;
                have.push(item);
            }
            Err(_) => out.too_large += 1,
        }
    }
    out
}

/// The library as an `.excalidrawlib` file (Excalidraw imports it).
pub fn export(index: &IndexDoc) -> String {
    notekpr_draw::file::write_library(&items(index))
}

/// What [`merge`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Merged {
    /// One per change, in order.
    pub updates: Vec<Vec<u8>>,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    /// New in the file but saved already (the same elements), left out.
    pub already: usize,
    /// Too large to keep ([`LibraryError::TooLarge`]), left out.
    pub too_large: usize,
}

impl Merged {
    /// Whether the library changed.
    pub fn any(&self) -> bool {
        !self.updates.is_empty()
    }
}

/// A library file edited elsewhere — the Markdown folder's `Saved
/// shapes.excalidrawlib` — merged in shape by shape: what changed between
/// `base` (the shapes as the file held them when last written or read) and
/// `file` (what it holds now) is applied to the library, and shapes the
/// file didn't touch stay as they are here, changes made meanwhile
/// included. A shape new in the file is added unless saved already (as
/// [`import`]); one changed in it replaces the library's, whole; one taken
/// out of it is removed. Where both sides changed the same shape, the
/// file's change wins.
pub fn merge(
    index: &IndexDoc,
    base: &[LibraryItem],
    file: &[LibraryItem],
    budget: usize,
) -> Merged {
    use std::collections::{HashMap, HashSet};
    let mut out = Merged::default();
    let base: HashMap<&str, serde_json::Value> =
        base.iter().map(|i| (i.id.as_str(), item_json(i))).collect();
    let mut have = items(index);
    // (A file naming an id twice: the first one counts.)
    let mut seen: HashSet<&str> = HashSet::new();
    let file: Vec<&LibraryItem> = file.iter().filter(|i| seen.insert(i.id.as_str())).collect();
    // Taken out first: a shape whose ids were all made new in the file is
    // the new one, not one saved already.
    let gone: Vec<String> = have
        .iter()
        .filter(|h| base.contains_key(h.id.as_str()) && !seen.contains(h.id.as_str()))
        .map(|h| h.id.clone())
        .collect();
    if let Some(u) = remove(index, gone.iter().map(String::as_str)) {
        out.removed = gone.len();
        out.updates.push(u);
        have.retain(|h| !gone.contains(&h.id));
    }
    for item in file {
        let json = item_json(item);
        let was = base.get(item.id.as_str());
        if was == Some(&json) {
            continue;
        }
        // As it is here already (made so here too, or added elsewhere).
        let same_here = have.iter().any(|h| h.id == item.id && item_json(h) == json);
        if was.is_none() && (same_here || is_duplicate(&have, item)) {
            out.already += 1;
            continue;
        }
        if same_here {
            continue;
        }
        match add(index, item, budget) {
            Ok(None) => {}
            Ok(Some(u)) => {
                out.updates.push(u);
                if was.is_some() {
                    out.changed += 1;
                } else {
                    out.added += 1;
                    have.push(item.clone());
                }
            }
            Err(_) => out.too_large += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests;
