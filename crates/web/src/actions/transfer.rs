//! Export and import: a vault, or the whole account, as a `.zip` of
//! Markdown files, and files brought into a vault.

use super::*;

// ------------------------------------------------------------------ export / import

pub async fn export_vault(vault: &str) {
    let name = state::step(|c| c.vault_name(vault));
    info("Preparing export…");
    let (entries, _) = vault_export(vault).await;
    let zip = match zipfile::write(&entries) {
        Ok(z) => z,
        Err(e) => {
            error(format!("Export failed: {e}"));
            return;
        }
    };
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    util::download(&format!("{}.zip", safe.trim()), "application/zip", &zip);
    success(format!("Exported {} items.", entries.len()));
}

/// The icons and pictures of a vault's notes, files and folders, by path.
#[derive(Default)]
struct Looks {
    icons: BTreeMap<String, String>,
    pictures: BTreeMap<String, Picture>,
}

/// A vault's files for an export, at their paths in the vault (comments as
/// Markdown under `_comments/`), and the icons of its notes, files and
/// folders.
async fn vault_export(vault: &str) -> (Vec<zipfile::Entry>, Looks) {
    let mut entries = Vec::new();
    let mut looks = Looks::default();
    // Each note's comments go to `_comments/` (after the vault's own files,
    // which keep their paths); their authors by name.
    let mut commented = Vec::new();
    for e in state::step(|c| c.live_entries(vault)) {
        if let Some(i) = &e.icon {
            looks.icons.insert(e.path.clone(), i.clone());
        }
        if let Some(p) = &e.picture {
            looks.pictures.insert(e.path.clone(), p.clone());
        }
        match e.kind {
            EntryKind::Note => {
                let (text, has_comments) = step(|c| {
                    let r = c.replicas.get(vault);
                    (
                        r.map(|r| r.note_text(&e.id)).unwrap_or_default(),
                        r.is_some_and(|r| r.comments.contains_key(&e.id)),
                    )
                });
                if has_comments {
                    commented.push((e.id.clone(), e.path.clone()));
                }
                entries.push(zipfile::Entry {
                    name: e.path.clone(),
                    data: text.into_bytes(),
                });
            }
            // As a .drawing file.
            EntryKind::Drawing => {
                let scene = step(|c| {
                    c.replicas
                        .get(vault)
                        .and_then(|r| r.notes.get(&e.id))
                        .map(|d| d.drawing().scene())
                        .unwrap_or_default()
                });
                // The pictures it shows inside.
                let scene = crate::drawings::with_pictures(vault, scene).await;
                entries.push(zipfile::Entry {
                    name: e.path.clone(),
                    data: notekpr_draw::file::write_drawing(&scene).into_bytes(),
                });
            }
            EntryKind::Attachment => match attachment_bytes(vault, &e.id).await {
                Some(b) => entries.push(zipfile::Entry {
                    name: e.path.clone(),
                    data: b,
                }),
                None => error(format!("Skipped {} (download failed)", e.path)),
            },
            EntryKind::Folder => entries.push(zipfile::Entry {
                name: format!("{}/.keep", e.path),
                data: vec![],
            }),
        }
    }
    let mut taken: std::collections::BTreeSet<String> =
        entries.iter().map(|e| e.name.to_lowercase()).collect();
    for (id, path) in commented {
        state::learn_commenters(vault.to_string(), id.clone()).await;
        let Some(md) = step(|c| state::comments_markdown(c, vault, &id, paths::title(&path)))
        else {
            continue;
        };
        let at = paths::unique(&notekpr_core::comments::export_path(&path), |p| {
            taken.contains(&p.to_lowercase())
        });
        taken.insert(at.to_lowercase());
        entries.push(zipfile::Entry {
            name: at,
            data: md.into_bytes(),
        });
    }
    (entries, looks)
}

/// Export the vaults chosen, and the Personal storage (quick notes, saved
/// shapes), as one `.zip` that [`import_account`] reads back — on this
/// server or another (to move there). See `notekpr_core::account_export`.
pub async fn export_account(vaults: Vec<String>, personal: bool) {
    use notekpr_core::account_export::{self, ExportedVault, Manifest};
    info("Preparing export…");
    let names: Vec<String> = step(|c| vaults.iter().map(|v| c.vault_name(v)).collect());
    let folders =
        account_export::folder_names(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let mut manifest = Manifest {
        format: account_export::FORMAT,
        created_at: now(),
        vaults: Vec::new(),
        quick_notes: None,
        saved_shapes: None,
    };
    let mut files = Vec::new();
    let within = |folder: &str, entries: Vec<zipfile::Entry>| -> Vec<zipfile::Entry> {
        entries
            .into_iter()
            .map(|e| zipfile::Entry {
                name: format!("{folder}/{}", e.name),
                data: e.data,
            })
            .collect()
    };
    for (v, folder) in vaults.iter().zip(folders) {
        let (entries, looks) = vault_export(v).await;
        files.extend(within(&folder, entries));
        let meta = step(|c| c.replicas.get(v).map(|r| r.meta.clone()))
            .unwrap_or_else(|| VaultMeta::named(&folder));
        manifest.vaults.push(ExportedVault {
            folder,
            meta,
            icons: looks.icons,
            pictures: looks.pictures,
        });
    }
    let mut shapes = 0;
    if personal && let Some(q) = step(|c| c.quick_notes()) {
        let (entries, _) = vault_export(&q).await;
        files.extend(within(notekpr_core::quick::NAME, entries));
        manifest.quick_notes = Some(notekpr_core::quick::NAME.to_string());
        // The saved shapes, as a file beside the folders.
        let items = crate::drawing::library::items();
        if !items.is_empty() {
            shapes = items.len();
            files.push(zipfile::Entry {
                name: account_export::SAVED_SHAPES_FILE.to_string(),
                data: notekpr_draw::file::write_library(&items).into_bytes(),
            });
            manifest.saved_shapes = Some(account_export::SAVED_SHAPES_FILE.to_string());
        }
    }
    files.insert(
        0,
        zipfile::Entry {
            name: account_export::MANIFEST.to_string(),
            data: serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
        },
    );
    let zip = match zipfile::write(&files) {
        Ok(z) => z,
        Err(e) => {
            error(format!("Export failed: {e}"));
            return;
        }
    };
    let d = js_sys::Date::new_0();
    let name = format!(
        "notekpr {:04}-{:02}-{:02}.zip",
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date()
    );
    util::download(&name, "application/zip", &zip);
    let mut what = vec![util::count(manifest.vaults.len(), "vault", "vaults")];
    if manifest.quick_notes.is_some() {
        what.push("your quick notes".into());
    }
    if shapes > 0 {
        what.push(util::count(shapes, "saved shape", "saved shapes"));
    }
    success(format!("Exported {}.", util::join_and(&what)));
}

/// Import an export made by [`export_account`] (here or on another server):
/// its vaults are created again — a name already taken gets a number — and
/// its quick notes join this account's, as many as there's room for.
pub async fn import_account(files: Vec<(String, Vec<u8>)>) {
    use notekpr_core::account_export;
    let unpacked = match account_export::unpack(files) {
        Ok(u) => u,
        Err(e) => {
            error(e.to_string());
            return;
        }
    };
    let quick: Vec<(String, Vec<u8>)> = unpacked
        .quick_notes
        .unwrap_or_default()
        .into_iter()
        .filter(|(p, _)| notekpr_core::quick::is_top_level(p))
        .collect();
    let quick_count = quick.iter().filter(|(p, _)| paths::is_note(p)).count();
    let shapes = unpacked
        .saved_shapes
        .map(|f| String::from_utf8_lossy(&f).into_owned());
    let mut what: Vec<String> = unpacked
        .vaults
        .iter()
        .map(|(v, _)| format!("“{}”", v.meta.name))
        .collect();
    if quick_count > 0 {
        what.push(util::count(quick_count, "quick note", "quick notes"));
    }
    if shapes.is_some() {
        what.push("your saved shapes".into());
    }
    if what.is_empty() {
        info("This export holds nothing to import.");
        return;
    }
    if !ask::confirm(format!("Import {}?", what.join(", ")))
        .text("Vaults are created anew, without their history or comments.")
        .button("Import")
        .await
    {
        return;
    }
    let (mut vaults, mut notes, mut drawings, mut atts) = (0, 0, 0, 0);
    for (v, files) in unpacked.vaults {
        let taken: std::collections::HashSet<String> = step(|c| {
            c.replicas
                .keys()
                .filter(|id| !c.is_quick_notes(id))
                .map(|id| c.vault_name(id).to_lowercase())
                .collect()
        });
        let name = account_export::unique_name(v.meta.name.trim(), |n| {
            taken.contains(&n.to_lowercase()) || notekpr_core::quick::is_reserved_name(n)
        });
        let id = match create_vault_of(&name, VaultKind::Regular).await {
            Ok(Some(id)) => id,
            Ok(None) => continue,
            Err(e) => {
                error(format!("Could not create the vault “{name}”: {e}"));
                continue;
            }
        };
        vaults += 1;
        let meta = v.meta.clone();
        if meta.description.is_some() || meta.icon.is_some() || meta.picture.is_some() {
            update_vault_meta(&id, |m| {
                m.description = meta.description;
                m.icon = meta.icon;
                m.picture = meta.picture;
                Ok(())
            })
            .await;
        }
        let got = import_files(&id, files, false).await;
        notes += got.notes;
        drawings += got.drawings;
        atts += got.files;
        let entry = |path: &str| {
            step(|c| {
                c.replicas
                    .get(&id)
                    .and_then(|r| r.index.find_by_path(path))
                    .map(|e| e.id)
            })
        };
        for (path, icon) in &v.icons {
            set_entry_icon(&id, entry(path).as_deref(), path, icon);
        }
        for (path, p) in &v.pictures {
            if p.fits(Picture::ENTRY) {
                change_entry_icon(&id, entry(path).as_deref(), path, |ix, e| {
                    ix.set_picture(e, p)
                });
            }
        }
    }
    let mut quick_in = 0;
    if quick_count > 0 {
        let q = match step(|c| c.quick_notes()) {
            Some(q) => Some(q),
            None => create_vault_of(notekpr_core::quick::NAME, VaultKind::QuickNotes)
                .await
                .ok()
                .flatten(),
        };
        if let Some(q) = q {
            // As many notes as there's room for (and every file).
            let room = crate::quick::limit().max().map_or(usize::MAX, |m| {
                (m as usize).saturating_sub(crate::quick::count())
            });
            let mut left = room;
            let quick: Vec<(String, Vec<u8>)> = quick
                .into_iter()
                .filter(|(p, _)| {
                    if !paths::is_note(p) {
                        return true;
                    }
                    let fits = left > 0;
                    left = left.saturating_sub(1);
                    fits
                })
                .collect();
            let got = import_files(&q, quick, false).await;
            quick_in = got.notes;
            atts += got.files;
            if quick_in < quick_count {
                info(format!(
                    "{} didn't fit: {}",
                    util::count(quick_count - quick_in, "quick note", "quick notes"),
                    notekpr_core::quick::full_message(crate::quick::limit())
                ));
            }
        }
    }
    // The saved shapes join this account's (said on their own).
    if let Some(text) = shapes {
        crate::drawing::library::import(text).await;
    }
    let mut what = vec![
        util::count(vaults, "vault", "vaults"),
        util::count(notes, "note", "notes"),
    ];
    if drawings > 0 {
        what.push(util::count(drawings, "drawing", "drawings"));
    }
    what.push(util::count(atts, "file", "files"));
    if quick_in > 0 {
        what.push(util::count(quick_in, "quick note", "quick notes"));
    }
    success(format!("Imported {}.", util::join_and(&what)));
}

/// Import Markdown files and attachments, preserving folders.
pub async fn import(vault: &str, files: Vec<(String, Vec<u8>)>) {
    let got = import_files(vault, files, true).await;
    success(format!(
        "Imported {}{} and {} (of {}).",
        util::count(got.notes, "note", "notes"),
        if got.drawings > 0 {
            format!(", {}", util::count(got.drawings, "drawing", "drawings"))
        } else {
            String::new()
        },
        util::count(got.files, "file", "files"),
        got.total
    ));
}

/// What [`import_files`] brought in, of how many files.
#[derive(Default)]
pub(crate) struct Imported {
    pub notes: usize,
    pub drawings: usize,
    pub files: usize,
    pub total: usize,
}

/// Bring files into a vault, keeping their folders (an export's empty ones,
/// `folder/.keep`, too): how many notes, drawings and files came in, of how
/// many. Drawing files (ours, Excalidraw's, Obsidian's) become drawings.
/// `strip_top`: files all in one folder (a folder upload, a zip of one) go
/// to the top level.
pub(crate) async fn import_files(
    vault: &str,
    mut files: Vec<(String, Vec<u8>)>,
    strip_top: bool,
) -> Imported {
    let hidden = |s: &str| s.starts_with('.') || s == "__MACOSX";
    files.retain(|(p, _)| {
        let (dirs, last) = p.rsplit_once('/').unwrap_or(("", p));
        !dirs.split('/').any(hidden) && (!hidden(last) || last == ".keep")
    });
    // Drop a single common top-level folder (from folder uploads or zips).
    let top: Option<String> = files
        .first()
        .and_then(|(p, _)| p.split('/').next().map(str::to_string));
    if let Some(t) = top.filter(|_| strip_top)
        && files.len() > 1
        && files.iter().all(|(p, _)| p.starts_with(&format!("{t}/")))
    {
        for (p, _) in &mut files {
            *p = p[t.len() + 1..].to_string();
        }
    }
    // An export's comments aren't notes, and can't be brought back (they
    // are signed by their authors).
    let before = files.len();
    files.retain(|(p, _)| p.split('/').next() != Some(notekpr_core::comments::EXPORT_DIR));
    if files.len() < before {
        info("The export's comments (its _comments folder) are not imported.");
    }
    // Empty folders.
    let folders: Vec<String> = files
        .iter()
        .filter_map(|(p, _)| notekpr_core::account_export::kept_folder(p))
        .filter_map(|f| paths::normalize(f).ok())
        .collect();
    files.retain(|(p, _)| !p.ends_with("/.keep") && p != ".keep");
    step(|c| {
        for f in &folders {
            let exists = c
                .replicas
                .get(vault)
                .is_some_and(|r| r.index.folders().contains(f));
            if !exists && !c.is_quick_notes(vault) {
                new_folder_at(c, vault, f);
            }
        }
    });
    let mut got = Imported {
        total: files.len(),
        ..Imported::default()
    };
    let quick = step(|c| c.is_quick_notes(vault));
    let max = state::max_update_bytes();
    // Drawings last: the pictures they show may be among the files, made
    // once (by their bytes).
    let drawing_path = |path: &str, data: &[u8]| {
        let text = paths::is_note(path)
            .then(|| std::str::from_utf8(data).ok())
            .flatten();
        paths::drawing_path_of(path, text.unwrap_or_default())
    };
    files.sort_by_cached_key(|(p, data)| drawing_path(p, data).is_some());
    let mut known: HashMap<Vec<u8>, String> = HashMap::new();
    for (i, (path, data)) in files.into_iter().enumerate() {
        // Send in pushes of bounded size as we go, and let the page breathe.
        step(|c| {
            if state::outbox_bytes(c, vault) >= max {
                state::flush_now(c);
            }
        });
        if i % 20 == 19 {
            util::sleep(0).await;
        }
        let drawing = drawing_path(&path, &data)
            .filter(|_| !quick)
            .and_then(|to| {
                let text = std::str::from_utf8(&data).ok()?;
                let mut ids = notekpr_draw::restore::Ids::new(js_sys::Date::now() as u64);
                let d = notekpr_draw::file::read_drawing(text, &mut ids).ok()?;
                Some((paths::normalize(&to).ok()?, d.scene))
            });
        if let Some((to, mut scene)) = drawing {
            scene.files = adopt_pictures(vault, &to, scene.files, &mut known).await;
            step(|c| new_drawing_at(c, vault, &to, &scene));
            got.drawings += 1;
        } else if paths::is_note(&path) {
            let text = String::from_utf8_lossy(&data).replace("\r\n", "\n");
            let folder = paths::parent(&path).to_string();
            let title = paths::title(&path).to_string();
            if create_note_with(vault, &folder, &title, &text)
                .await
                .is_some()
            {
                got.notes += 1;
            }
        } else if let Some((id, _)) = upload_file(vault, &path, &data).await {
            if util::mime_for(&path).starts_with("image/") {
                known.insert(data, id);
            }
            got.files += 1;
        }
    }
    step(state::flush_now);
    state::ui().tree_rev.update(|v| *v += 1);
    got
}

pub async fn files_to_import(files: Vec<web_sys::File>) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for f in files {
        let rel = js_sys::Reflect::get(&f, &"webkitRelativePath".into())
            .ok()
            .and_then(|v| v.as_string())
            .filter(|s| !s.is_empty());
        let name = rel.unwrap_or_else(|| f.name());
        let Some(bytes) = util::read_file(&f).await else {
            continue;
        };
        if name.to_lowercase().ends_with(".zip") {
            match zipfile::read(&bytes) {
                Ok(entries) => out.extend(entries.into_iter().map(|e| (e.name, e.data))),
                Err(e) => error(format!("{name}: {e}")),
            }
        } else {
            out.push((name, bytes));
        }
    }
    out
}
