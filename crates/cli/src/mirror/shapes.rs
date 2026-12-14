//! The saved shapes' file at the mirror's top level.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use notekpr_core::protocol::INDEX_OBJECT_ID;

use crate::ui;
use crate::vault::{Vault, content_hash};

use super::disk::{DiskState, Node, Replaced, disk_state, now_ns, replace_if_unchanged, stat};
use super::{MirrorVault, SHAPES_FILE, ShapesRecord};

// ---------------------------------------------------------------- saved shapes

/// The saved shapes as kept, in short: whether they changed since the file
/// was written.
fn shapes_fingerprint(v: &Vault) -> String {
    let mut entries = v.replica.index.library_entries();
    entries.sort();
    let mut all = Vec::new();
    for (id, json) in entries {
        all.extend_from_slice(id.as_bytes());
        all.push(0);
        all.extend_from_slice(json.as_bytes());
        all.push(0);
    }
    content_hash(&all)
}

/// The shapes of a library file; `None` if it isn't one (yet: an editor
/// may be halfway through saving).
fn shapes_from_file(data: &[u8]) -> Option<Vec<notekpr_core::library::LibraryItem>> {
    let text = std::str::from_utf8(data).ok()?;
    let mut ids = notekpr_draw::restore::Ids::new(now_ns() as u64);
    notekpr_draw::file::read_library(text, notekpr_core::now_ms() as f64, &mut ids).ok()
}

/// Shapes by id, as a [`ShapesRecord`] keeps them.
fn shapes_base(
    items: &[notekpr_core::library::LibraryItem],
) -> BTreeMap<String, serde_json::Value> {
    items
        .iter()
        .map(|i| (i.id.clone(), notekpr_draw::library::item_json(i)))
        .collect()
}

/// [`shapes_base`] read back.
fn base_shapes(
    base: &BTreeMap<String, serde_json::Value>,
) -> Vec<notekpr_core::library::LibraryItem> {
    let mut ids = notekpr_draw::restore::Ids::new(now_ns() as u64);
    base.iter()
        .filter_map(|(id, v)| notekpr_draw::library::read_item(v, Some(id), 0.0, &mut ids))
        .collect()
}

/// What [`sync_shapes`] did.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct ShapesDone {
    /// An edit of the file was merged into the saved shapes.
    pub(super) ingested: bool,
    /// The file was written.
    pub(super) written: bool,
}

/// The saved shapes' file at the mirror's top level (`root`), kept with the
/// Personal storage (`v`, mirrored by `mv`). An edit of the file is merged
/// in shape by shape against what it last held (`notekpr_core::library::
/// merge`): shapes added, changed or taken out there are added, changed or
/// removed, and changes made elsewhere meanwhile to other shapes stay. A
/// file that isn't a library (any more) is left alone with a warning and
/// changes nothing. With `write`, the file is then written when the shapes
/// changed — unless it was edited meanwhile (the next pass reads it) — or
/// written again when it is gone: deleting it removes no shapes. With no
/// shapes and no file, there's none.
pub(super) fn sync_shapes(
    mv: &mut MirrorVault,
    root: &Path,
    v: &mut Vault,
    writable: bool,
    write: bool,
) -> Result<ShapesDone> {
    let mut done = ShapesDone::default();
    let path = root.join(SHAPES_FILE);
    // 1. An edit on disk, merged in.
    let on_disk = match stat(&path)? {
        Node::Other => {
            mv.warn_once(
                "shapes:other",
                &format!(
                    "mirror: {SHAPES_FILE} is not a file; the saved shapes are not mirrored until it is"
                ),
            );
            return Ok(done);
        }
        Node::Missing => None,
        Node::File(st) => {
            let edited = match mv.state.shapes.as_mut() {
                Some(rec) => match disk_state(&path, rec)? {
                    DiskState::Modified(data, st) => Some((data, st)),
                    DiskState::Unchanged(_) => None,
                    // (Gone or replaced this very moment: the next pass.)
                    DiskState::Missing | DiskState::NotAFile => return Ok(done),
                },
                // Not ours yet: one made here, or kept from before.
                None => Some((std::fs::read(&path)?, st)),
            };
            match edited {
                None => Some(st),
                // Left alone: neither read nor written over.
                Some(_) if !writable => return Ok(done),
                Some((data, st)) => {
                    let Some(file) = shapes_from_file(&data) else {
                        mv.warn_once(
                            "shapes:broken",
                            &format!(
                                "mirror: {SHAPES_FILE} is not an Excalidraw library (any more); it is left \
                                 alone, and your saved shapes stay as they are until it is one again"
                            ),
                        );
                        return Ok(done);
                    };
                    mv.warned.remove("shapes:broken");
                    let base = mv
                        .state
                        .shapes
                        .as_ref()
                        .map(|r| base_shapes(&r.base))
                        .unwrap_or_default();
                    let merged = notekpr_core::library::merge(
                        &v.replica.index,
                        &base,
                        &file,
                        v.update_budget(),
                    );
                    for u in &merged.updates {
                        v.record(INDEX_OBJECT_ID, u.clone())?;
                    }
                    if merged.too_large > 0 {
                        ui::warn(&format!(
                            "mirror: {} shape(s) in {SHAPES_FILE} are too large for this server and were not saved",
                            merged.too_large
                        ));
                    }
                    done.ingested = merged.any();
                    mv.state.shapes = Some(ShapesRecord {
                        hash: content_hash(&data),
                        size: st.size,
                        mtime_ns: st.mtime_ns,
                        checked_ns: now_ns(),
                        entries: String::new(),
                        base: shapes_base(&file),
                    });
                    mv.dirty = true;
                    Some(st)
                }
            }
        }
    };
    if !write {
        return Ok(done);
    }
    // 2. The shapes, written when they changed. (Twice at most: what an
    // editor saved at the very last moment is merged in, and written.)
    let mut expected = on_disk;
    for _ in 0..2 {
        let fingerprint = shapes_fingerprint(v);
        if expected.is_some()
            && mv
                .state
                .shapes
                .as_ref()
                .is_some_and(|r| r.entries == fingerprint)
        {
            break;
        }
        let items = notekpr_core::library::items(&v.replica.index);
        if expected.is_none() && items.is_empty() {
            // No shapes, no file.
            if mv.state.shapes.take().is_some() {
                mv.dirty = true;
            }
            break;
        }
        let text = notekpr_draw::file::write_library(&items);
        let hash = content_hash(text.as_bytes());
        if let (Some(rec), Some(_)) = (mv.state.shapes.as_mut(), expected)
            && rec.hash == hash
        {
            rec.entries = fingerprint;
            mv.dirty = true;
            break;
        }
        let before = mv.state.shapes.as_ref().map(|r| base_shapes(&r.base));
        let replaced = replace_if_unchanged(&path, text.as_bytes(), expected)?;
        if replaced == Replaced::Changed {
            // Edited meanwhile: the next pass reads it.
            break;
        }
        let st = match stat(&path)? {
            Node::File(st) => st,
            _ => break,
        };
        done.written = true;
        mv.state.shapes = Some(ShapesRecord {
            hash,
            size: st.size,
            mtime_ns: st.mtime_ns,
            checked_ns: now_ns(),
            entries: fingerprint,
            base: shapes_base(&items),
        });
        mv.dirty = true;
        let Replaced::Recovered(saved) = replaced else {
            break;
        };
        // What the editor saved, against what the file held before.
        if writable && let Some(file) = shapes_from_file(&saved) {
            let merged = notekpr_core::library::merge(
                &v.replica.index,
                &before.unwrap_or_default(),
                &file,
                v.update_budget(),
            );
            for u in &merged.updates {
                v.record(INDEX_OBJECT_ID, u.clone())?;
            }
            done.ingested |= merged.any();
        }
        expected = Some(st);
    }
    Ok(done)
}
