//! Attachments (files in notes): loading, opening and downloading them,
//! and uploading files.

use super::*;

// ------------------------------------------------------------------ attachments

thread_local! {
    static WAITING_EDITORS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn cached_attachment_url(vault: &str, id: &str) -> Option<String> {
    step(|c| c.attachment_urls.get(&format!("{vault}:{id}")).cloned())
}

pub async fn attachment_bytes(vault: &str, id: &str) -> Option<Vec<u8>> {
    let ct = api::get_bytes(&format!("/vaults/{vault}/attachments/{id}"))
        .await
        .ok()?;
    step(|c| c.replicas.get(vault)?.decrypt_attachment(id, &ct).ok())
}

/// Whether an entry is a drawing.
pub fn is_drawing(vault: &str, id: &str) -> bool {
    step(|c| c.entry(vault, id)).is_some_and(|e| e.kind == EntryKind::Drawing)
}

/// What an embed shows, as a URL: an attachment, or the preview of a
/// drawing (or of another app's drawing file).
pub async fn load_embed(vault: &str, id: &str) -> Option<String> {
    if crate::drawings::shows_as_drawing(vault, id) {
        crate::drawings::load_preview(vault, id).await
    } else {
        load_attachment(vault, id).await
    }
}

/// Load, decrypt and cache an attachment as a blob URL. Asked again while
/// it loads (the editor and the reading view both show it), it waits for
/// that load.
pub async fn load_attachment(vault: &str, id: &str) -> Option<String> {
    enum Start {
        Cached(String),
        Wait(futures::channel::oneshot::Receiver<Option<String>>),
        Load(String),
    }
    let key = format!("{vault}:{id}");
    let start = step(|c| {
        if let Some(u) = c.attachment_urls.get(&key) {
            return Start::Cached(u.clone());
        }
        if let Some(waiting) = c.attachment_loading.get_mut(&key) {
            let (tx, rx) = futures::channel::oneshot::channel();
            waiting.push(tx);
            return Start::Wait(rx);
        }
        c.attachment_loading.insert(key.clone(), Vec::new());
        Start::Load(c.entry(vault, id).map(|e| e.path).unwrap_or_default())
    });
    let name = match start {
        Start::Cached(url) => return Some(url),
        Start::Wait(rx) => return rx.await.ok().flatten(),
        Start::Load(name) => name,
    };
    let bytes = attachment_bytes(vault, id).await;
    let url = bytes.and_then(|b| util::blob_url(&b, util::mime_for(&name)));
    let waiting = step(|c| {
        if let Some(u) = &url {
            c.attachment_urls.insert(key.clone(), u.clone());
        }
        c.attachment_loading.remove(&key).unwrap_or_default()
    });
    for tx in waiting {
        let _ = tx.send(url.clone());
    }
    url
}

/// Open an attachment's page: what it shows, and the notes using it
/// (another app's drawing file shows as a drawing, view-only).
pub fn open_attachment(vault: &str, id: &str) {
    if state::current_route().note() != Some((vault, id)) {
        navigate(Route::Note(vault.to_string(), id.to_string()));
    }
}

/// Show an attachment in a new tab if the browser can display it safely
/// (raster images, PDFs, videos, audio); download anything else.
pub async fn open_in_tab(vault: &str, id: &str) {
    let name = state::step(|c| c.entry(vault, id))
        .map(|e| e.path)
        .unwrap_or_default();
    // The desktop app's window opens no tabs: a download it is.
    if !util::opens_inline(&name) || crate::desktop::is_desktop() {
        download_attachment(vault, id).await;
        return;
    }
    if let Some(url) = load_attachment(vault, id).await {
        let _ = util::window().open_with_url_and_target_and_features(
            &url,
            "_blank",
            "noopener,noreferrer",
        );
    }
}

pub async fn download_attachment(vault: &str, id: &str) {
    let name = state::step(|c| c.entry(vault, id))
        .map(|e| paths::file_name(&e.path).to_string())
        .unwrap_or_else(|| "file".into());
    // Never hand the browser a type it might render as a document of this origin.
    let mime = if util::opens_inline(&name) {
        util::mime_for(&name)
    } else {
        "application/octet-stream"
    };
    if let Some(b) = attachment_bytes(vault, id).await {
        util::download(&name, mime, &b);
    } else {
        error("Could not download the file.");
    }
}

/// Files added to the note `note`: encrypted and uploaded to `attachments/`
/// beside it ([`attachments::folder_for`]), and the links to them —
/// embedded where they show in a note — each the shortest that finds it.
pub async fn attach_files(vault: &str, note: &str, files: Vec<web_sys::File>) -> Vec<String> {
    let Some(at) = live_path(vault, note) else {
        return vec![];
    };
    let uploaded = upload_files(vault, files, &attachments::folder_for(&at)).await;
    // From where the note is now (it may have moved meanwhile).
    let from = live_path(vault, note).unwrap_or(at);
    uploaded
        .into_iter()
        .map(|(id, path)| {
            let target = knowledge::link_target(vault, &id, &from)
                .unwrap_or_else(|| paths::file_name(&path).to_string());
            if util::shows_in_note(&path) {
                format!("![[{target}]]")
            } else {
                format!("[[{target}]]")
            }
        })
        .collect()
}

/// The path an entry of the vault shows at, if it is there (not trashed).
fn live_path(vault: &str, id: &str) -> Option<String> {
    step(|c| c.live_entries(vault))
        .into_iter()
        .find(|e| e.id == id)
        .map(|e| e.path)
}

/// Encrypt and upload files into `folder`, each under a name no other file
/// of the vault has ([`attachments::new_path`]): their ids and paths.
pub async fn upload_files(
    vault: &str,
    files: Vec<web_sys::File>,
    folder: &str,
) -> Vec<(String, String)> {
    let max = state::ui()
        .server
        .get_untracked()
        .map(|s| s.max_attachment_bytes)
        .unwrap_or(25 << 20);
    let mut uploaded = Vec::new();
    if step(|c| c.full.contains(vault)) {
        error(step(|c| {
            if c.is_quick_notes(vault) {
                "Your quick notes are full: files can't be added until they have room.".to_string()
            } else {
                format!(
                    "{} is full: files can't be added until it has room.",
                    c.vault_name(vault)
                )
            }
        }));
        return uploaded;
    }
    for f in files {
        let name = f.name();
        let size = f.size() as u64;
        if size > max {
            error(format!(
                "{name} is larger than {} and can't be uploaded.",
                util::human_bytes(max)
            ));
            continue;
        }
        let Some(bytes) = util::read_file(&f).await else {
            continue;
        };
        if let Some(up) = upload_new(vault, folder, &name, &bytes).await {
            uploaded.push(up);
        }
    }
    uploaded
}

/// Uploads a new file of the vault into `folder` under a name no other file
/// has ([`attachments::new_path`]): its id and path.
pub async fn upload_new(
    vault: &str,
    folder: &str,
    name: &str,
    bytes: &[u8],
) -> Option<(String, String)> {
    upload_as(vault, &paths::join(folder, name), bytes, true).await
}

/// Pictures a drawing's `files` hold inside (pasted, dropped, imported)
/// become files of the vault (in `attachments/` beside the drawing at
/// `drawing`, named after it) shown from there; those showing one of its
/// files already stay. `known`: pictures uploaded before in the same go,
/// by their bytes (not twice).
pub async fn adopt_pictures(
    vault: &str,
    drawing: &str,
    files: notekpr_draw::scene::Props,
    known: &mut HashMap<Vec<u8>, String>,
) -> notekpr_draw::scene::Props {
    use notekpr_core::pictures;
    let (folder, name) = (
        attachments::folder_for(drawing),
        paths::drawing_title(drawing).to_string(),
    );
    let mut out = notekpr_draw::scene::Props::new();
    for (file_id, f) in files {
        let created = f
            .get("created")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or_else(|| now() as f64);
        let live = pictures::attachment_of(&f).is_some_and(|a| {
            step(|c| c.entry(vault, a)).is_some_and(|e| e.kind == EntryKind::Attachment)
        });
        if live {
            out.insert(file_id, f);
            continue;
        }
        let inside = f
            .get("dataURL")
            .and_then(serde_json::Value::as_str)
            .and_then(pictures::decode_data_url);
        let Some((mime, bytes)) = inside else {
            out.insert(file_id, f);
            continue;
        };
        let att = match known.get(&bytes) {
            Some(a) => Some(a.clone()),
            None => upload_new(
                vault,
                &folder,
                &format!("{name}.{}", pictures::extension(&mime)),
                &bytes,
            )
            .await
            .map(|(id, _)| id),
        };
        let Some(att) = att else {
            continue;
        };
        known.insert(bytes, att.clone());
        out.insert(
            file_id.clone(),
            pictures::entry(&file_id, &mime, &att, created),
        );
    }
    out
}

/// Upload a file to `path` (or a free name beside it): its id and path.
pub(super) async fn upload_file(vault: &str, path: &str, bytes: &[u8]) -> Option<(String, String)> {
    upload_as(vault, path, bytes, false).await
}

/// Upload a file to `path`, or a free name beside it: one no other file of
/// the vault has with `own_name` ([`attachments::new_path`]), else a free
/// path. Its id and path.
async fn upload_as(
    vault: &str,
    path: &str,
    bytes: &[u8],
    own_name: bool,
) -> Option<(String, String)> {
    // Quick notes are flat.
    let path = if step(|c| c.is_quick_notes(vault)) {
        paths::file_name(path)
    } else {
        path
    };
    let id = state::new_id();
    let ct = step(|c| c.replicas.get(vault)?.encrypt_attachment(&id, bytes).ok())?;
    if let Err(e) = api::put_bytes(&format!("/vaults/{vault}/attachments/{id}"), &ct).await {
        error(format!("Upload failed: {e}"));
        return None;
    }
    let path = paths::normalize(path).ok()?;
    let path = step(|c| {
        let path = if own_name {
            let live = c.live_entries(vault);
            attachments::new_path(
                paths::parent(&path),
                paths::file_name(&path),
                live.iter().map(|e| e.path.as_str()),
            )
        } else {
            unique_path(c, vault, &path)
        };
        let mime = util::mime_for(&path);
        let size = Some(bytes.len() as u64);
        change_index(c, vault, |ix| {
            ix.create_with(&id, &path, EntryKind::Attachment, now(), size, Some(mime))
        });
        path
    });
    state::ui().tree_rev.update(|v| *v += 1);
    Some((id, path))
}
