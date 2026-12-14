//! Notes, drawings and folders: creating, duplicating, renaming,
//! moving and ordering them, their icons, the trash, favorites, moving
//! them to another vault, and going to links and headings.

use super::*;

// ------------------------------------------------------------------ notes & folders

pub(super) fn unique_path(c: &Core, vault: &str, path: &str) -> String {
    let taken: Vec<String> = c
        .live_entries(vault)
        .into_iter()
        .map(|e| e.path.to_lowercase())
        .collect();
    paths::unique(path, |p| taken.contains(&p.to_lowercase()))
}

/// Change the vault's file tree with `f` and send the change; false if
/// nothing changed.
pub(super) fn change_index(
    c: &mut Core,
    vault: &str,
    f: impl FnOnce(&IndexDoc) -> Option<Vec<u8>>,
) -> bool {
    let Some(u) = c.replicas.get(vault).and_then(|r| f(&r.index)) else {
        return false;
    };
    local_update(c, vault, INDEX_OBJECT_ID, u);
    true
}

pub async fn create_note_with(
    vault: &str,
    folder: &str,
    title: &str,
    text: &str,
) -> Option<String> {
    if !state::step(|c| c.can_write(vault)) {
        error("You can only read this vault.");
        return None;
    }
    // Quick notes are flat, and hold a limited number of notes.
    if state::step(|c| c.is_quick_notes(vault)) {
        if !folder.trim_matches('/').is_empty() {
            error("Quick notes have no folders: move the note to a vault first.");
            return None;
        }
        if !crate::quick::has_room() {
            error(notekpr_core::quick::full_message(crate::quick::limit()));
            return None;
        }
    }
    let title = if title.trim().is_empty() {
        "Untitled"
    } else {
        title.trim()
    };
    let safe: String = title
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let path = match paths::normalize_note(&paths::join(folder, &safe)) {
        Ok(p) => p,
        Err(e) => {
            error(e.to_string());
            return None;
        }
    };
    let id = step(|c| new_note_at(c, vault, &path, text));
    state::ui().tree_rev.update(|v| *v += 1);
    Some(id)
}

/// A new note at `path` (or a free name beside it) with `text`: its id.
fn new_note_at(c: &mut Core, vault: &str, path: &str, text: &str) -> String {
    let id = state::new_id();
    let path = unique_path(c, vault, path);
    // Its own key, registered before any of its content is sent.
    state::new_note_key(c, vault, &id, paths::title(&path));
    change_index(c, vault, |ix| ix.create(&id, &path, EntryKind::Note, now()));
    c.ensure_note_loaded(vault, &id);
    if !text.is_empty() {
        // Large texts become several updates, each within the server's limit.
        state::set_note_text(c, vault, &id, text);
    }
    id
}

/// Makes a drawing at `path` (or a free name beside it); its id.
pub(super) fn new_drawing_at(
    c: &mut Core,
    vault: &str,
    path: &str,
    scene: &notekpr_draw::scene::Scene,
) -> String {
    let id = state::new_id();
    let path = unique_path(c, vault, path);
    // Its own key, registered before any of its content is sent.
    state::new_note_key(c, vault, &id, paths::drawing_title(&path));
    change_index(c, vault, |ix| {
        ix.create(&id, &path, EntryKind::Drawing, now())
    });
    c.ensure_note_loaded(vault, &id);
    state::set_drawing(c, vault, &id, scene);
    id
}

/// An Excalidraw or Obsidian drawing file of the vault (a file, or a note
/// `X.excalidraw.md` or `X.md`) made a drawing beside it (`X.drawing`), its
/// pictures files of the vault; the file goes to the trash and the
/// drawing opens. Asked first: the other app loses the file.
pub async fn make_drawing_of(vault: &str, id: &str) {
    let Some(e) = step(|c| c.entry(vault, id)) else {
        return;
    };
    let note = (e.kind == EntryKind::Note)
        .then(|| step(|c| c.replicas.get(vault).map(|r| r.note_text(id))))
        .flatten();
    let Some(to) = paths::drawing_path_of(&e.path, note.as_deref().unwrap_or_default()) else {
        return;
    };
    let asked = ask::confirm(format!(
        "Make “{}” a drawing of notekpr's, to edit it here (with others too)?",
        paths::drawing_title(&to)
    ))
    .text(format!(
        "The file {} goes to the trash, so apps using your Markdown folder (Obsidian, say) \
         no longer have it there. The trash gives it back.",
        paths::file_name(&e.path)
    ))
    .button("Make it a drawing");
    if !asked.await {
        return;
    }
    let text = match e.kind {
        EntryKind::Note => note,
        _ => attachment_bytes(vault, id)
            .await
            .and_then(|b| String::from_utf8(b).ok()),
    };
    let mut ids = notekpr_draw::restore::Ids::new(js_sys::Date::now() as u64);
    let Some(d) = text.and_then(|t| notekpr_draw::file::read_drawing(&t, &mut ids).ok()) else {
        error("This file isn't a drawing Excalidraw or Obsidian made.");
        return;
    };
    if !crate::drawings::has_room_in(vault) {
        return;
    }
    let mut scene = d.scene;
    crate::drawings::link_vault_pictures(vault, &mut scene, &d.embedded);
    scene.files = adopt_pictures(vault, &to, scene.files, &mut HashMap::new()).await;
    let new = step(|c| {
        let new = new_drawing_at(c, vault, &to, &scene);
        change_index(c, vault, |ix| ix.trash(id, now()));
        new
    });
    state::ui().tree_rev.update(|v| *v += 1);
    success("Made a drawing of it; the file went to the trash.");
    navigate(Route::Note(vault.to_string(), new));
}

/// A new, empty drawing in `folder`, opened.
pub fn new_drawing(vault: &str, folder: &str) {
    if !state::step(|c| c.can_write(vault)) {
        error("You can only read this vault.");
        return;
    }
    if state::step(|c| c.is_quick_notes(vault)) {
        error("Quick notes hold notes: a drawing goes in a vault.");
        return;
    }
    if !crate::drawings::has_room_in(vault) {
        return;
    }
    let path = match paths::normalize_drawing(&paths::join(folder, "Untitled drawing")) {
        Ok(p) => p,
        Err(e) => {
            error(e.to_string());
            return;
        }
    };
    let (v, scene) = (vault.to_string(), notekpr_draw::scene::Scene::default());
    let id = step(|c| new_drawing_at(c, &v, &path, &scene));
    state::ui().tree_rev.update(|v| *v += 1);
    navigate(Route::Note(v, id));
}

pub fn new_note(vault: &str, folder: &str) {
    let (v, f) = (vault.to_string(), folder.to_string());
    leptos::task::spawn_local(async move {
        if let Some(id) = create_note_with(&v, &f, "Untitled", "").await {
            navigate(Route::Note(v, id));
            crate::views::note::focus_title_soon();
        }
    });
}

/// A copy of note or drawing `id` beside it, named after it with a number
/// ("Plan 2"), with its icon and, among siblings put in order by hand, its
/// place right after it; then opened. History, comments and shares stay
/// with the original.
pub fn duplicate(vault: &str, id: &str) {
    if !step(|c| c.can_write(vault)) {
        error("You can only read this vault.");
        return;
    }
    let Some(e) = step(|c| c.live_entries(vault).into_iter().find(|e| e.id == id)) else {
        return;
    };
    match e.kind {
        EntryKind::Note => {
            if step(|c| c.is_quick_notes(vault)) && !crate::quick::has_room() {
                error(notekpr_core::quick::full_message(crate::quick::limit()));
                return;
            }
        }
        EntryKind::Drawing => {
            if !crate::drawings::has_room_in(vault) {
                return;
            }
        }
        _ => return,
    }
    let copy = step(|c| {
        // All of it, or the copy would lack what hasn't arrived yet.
        if c.catching_up(vault) {
            return None;
        }
        let r = c.replicas.get(vault)?;
        let doc = r.notes.get(id).filter(|_| r.is_complete(id))?;
        let scene = (e.kind == EntryKind::Drawing).then(|| doc.drawing().scene());
        let text = if scene.is_none() {
            doc.text()
        } else {
            String::new()
        };
        let new = match &scene {
            Some(scene) => new_drawing_at(c, vault, &e.path, scene),
            None => new_note_at(c, vault, &e.path, &text),
        };
        if let Some(icon) = &e.icon {
            change_index(c, vault, |ix| ix.set_icon(&new, Some(icon)));
        }
        if let Some(p) = &e.picture {
            change_index(c, vault, |ix| ix.set_picture(&new, p));
        }
        let path = c
            .live_entries(vault)
            .into_iter()
            .find(|x| x.id == new)
            .map(|x| x.path);
        Some((new, path))
    });
    let Some((new, path)) = copy else {
        error("It hasn't all arrived from the server yet: try again in a moment.");
        return;
    };
    state::ui().tree_rev.update(|v| *v += 1);
    if let (Some(_), Some(path)) = (&e.order, path) {
        // Best effort: elsewhere, the copy is still there.
        let _ = place_entry(vault, &path, &Spot::After(e.path.clone()));
    }
    navigate(Route::Note(vault.to_string(), new));
}

/// Set a note's or folder's icon ("" removes it). A folder that only
/// exists as the parent of others (`id` `None`) gets an entry for it first.
/// `false` if nothing changed.
pub fn set_entry_icon(vault: &str, id: Option<&str>, path: &str, icon: &str) -> bool {
    let icon = match notekpr_core::doc::clean_icon(icon) {
        Ok(i) => i,
        Err(e) => {
            error(e);
            return false;
        }
    };
    if id.is_none() && icon.is_none() {
        return false;
    }
    change_entry_icon(vault, id, path, |ix, id| ix.set_icon(id, icon.as_deref()))
}

/// Give a note or folder a picture as its icon (as [`set_entry_icon`]). It
/// is offered again among the recent pictures.
pub fn set_entry_picture(vault: &str, id: Option<&str>, path: &str, picture: &Picture) -> bool {
    step(|c| state::used_picture(c, picture));
    change_entry_icon(vault, id, path, |ix, id| ix.set_picture(id, picture))
}

pub(super) fn change_entry_icon(
    vault: &str,
    id: Option<&str>,
    path: &str,
    change: impl FnOnce(&IndexDoc, &str) -> Option<Vec<u8>>,
) -> bool {
    let (changed, shared) = step(|c| {
        let id = folder_entry(c, vault, path, id);
        let changed = change_index(c, vault, |ix| change(ix, &id));
        (changed, state::is_shared_note(c, vault, &id).then_some(id))
    });
    // People the note is shared with see its icon too.
    if let Some(note) = shared {
        leptos::task::spawn_local(update_note_meta(vault.to_string(), note));
    }
    if changed {
        state::ui().tree_rev.update(|v| *v += 1);
    }
    changed
}

/// The id of the entry at `path`, else (a folder that only exists as the
/// parent of others) of a new folder entry for it.
fn folder_entry(c: &mut Core, vault: &str, path: &str, id: Option<&str>) -> String {
    if let Some(id) = id {
        return id.to_string();
    }
    let id = state::new_id();
    change_index(c, vault, |ix| {
        ix.create(&id, path, EntryKind::Folder, now())
    });
    id
}

pub fn create_folder(vault: &str, path: &str) {
    let Ok(p) = paths::normalize(path) else {
        error("Invalid folder name");
        return;
    };
    step(|c| new_folder_at(c, vault, &p));
    state::ui().tree_rev.update(|v| *v += 1);
}

/// A new folder at `path` (or a free name beside it): its id.
pub(super) fn new_folder_at(c: &mut Core, vault: &str, path: &str) -> String {
    let id = state::new_id();
    let path = unique_path(c, vault, path);
    change_index(c, vault, |ix| {
        ix.create(&id, &path, EntryKind::Folder, now())
    });
    id
}

/// Rename a note, drawing, attachment or explicit folder. Wiki links
/// pointing to a renamed note are updated in every note of the vault.
pub fn rename_entry(vault: &str, id: &str, new_name: &str) -> Result<(), String> {
    let e = state::step(|c| c.entry(vault, id)).ok_or("not found")?;
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name.contains('/') {
        return Err("Names can't be empty or contain '/'.".into());
    }
    let parent = paths::parent(&e.path).to_string();
    let mut new_path = paths::join(&parent, new_name);
    if e.kind == EntryKind::Note {
        new_path = paths::normalize_note(&new_path).map_err(|e| e.to_string())?;
    } else if e.kind == EntryKind::Drawing {
        new_path = paths::normalize_drawing(&new_path).map_err(|e| e.to_string())?;
    } else {
        new_path = paths::normalize(&new_path).map_err(|e| e.to_string())?;
    }
    if new_path == e.path {
        return Ok(());
    }
    if state::step(|c| c.live_entries(vault))
        .iter()
        .any(|x| x.id != id && x.path.eq_ignore_ascii_case(&new_path))
    {
        return Err("Something with that name already exists here.".into());
    }
    if matches!(e.kind, EntryKind::Folder | EntryKind::Attachment) {
        // A folder takes along the files only its notes use; links keep
        // finding a file renamed, and those in a folder renamed.
        let m = match e.kind {
            EntryKind::Folder => attachments::Move::Folder {
                from: e.path.clone(),
                to: new_path,
            },
            _ => attachments::Move::Entry {
                id: id.to_string(),
                to: new_path,
            },
        };
        let (_, links) = step(|c| move_with_along(c, vault, &m));
        links_updated(vault, links);
    } else {
        let old_title = e.title().to_string();
        let old_path = e.path.clone();
        let shared = step(|c| {
            change_index(c, vault, |ix| ix.rename(id, &new_path, now()));
            state::is_shared_note(c, vault, id)
        });
        if shared && paths::title(&new_path) != old_title {
            leptos::task::spawn_local(update_note_meta(vault.to_string(), id.to_string()));
        }
        if e.kind == EntryKind::Note && paths::title(&new_path) != old_title {
            update_links_after_rename(vault, id, &old_path, paths::title(&new_path));
        }
        // Notes embed a drawing by its file name.
        if e.kind == EntryKind::Drawing
            && paths::file_name(&new_path) != paths::file_name(&old_path)
        {
            update_links_after_rename(vault, id, &old_path, paths::file_name(&new_path));
        }
    }
    state::ui().tree_rev.update(|v| *v += 1);
    Ok(())
}

/// Move within the vault, with what goes along ([`attachments::along`]):
/// the files only what moves uses, and the links rewritten to keep finding
/// what they found. How many files went along, and in how many notes links
/// changed.
fn move_with_along(c: &mut Core, vault: &str, m: &attachments::Move) -> (usize, usize) {
    let along = c
        .replicas
        .get(vault)
        .map(|r| attachments::along(r, m, |_| true))
        .unwrap_or_default();
    match m {
        attachments::Move::Entry { id, to } => {
            change_index(c, vault, |ix| ix.rename(id, to, now()))
        }
        attachments::Move::Folder { from, to } => {
            change_index(c, vault, |ix| ix.rename_folder(from, to, now()))
        }
    };
    for (id, path) in &along.files {
        change_index(c, vault, |ix| ix.rename(id, path, now()));
    }
    let links = along
        .texts
        .iter()
        .filter(|(id, text)| state::set_note_text(c, vault, id, text) > 0)
        .count();
    (along.files.len(), links)
}

/// Say that links changed in `notes` notes, and show the open one's.
fn links_updated(vault: &str, notes: usize) {
    if notes > 0 {
        info(format!(
            "Updated links in {notes} note{}.",
            if notes == 1 { "" } else { "s" }
        ));
        refresh_open_editor(vault);
    }
}

/// What to say once something moved, with `files` attachments along.
pub fn moved_message(files: usize) -> String {
    match files {
        0 => "Moved.".into(),
        1 => "Moved, with its attachment.".into(),
        n => format!("Moved, with its {n} attachments."),
    }
}

fn update_links_after_rename(vault: &str, id: &str, old_path: &str, new_title: &str) {
    // Resolve against the old tree so links that used the old name still match.
    let mut cands: Vec<(String, String)> = state::step(|c| c.live_entries(vault))
        .into_iter()
        .map(|e| (e.id, e.path))
        .collect();
    for c in &mut cands {
        if c.0 == id {
            c.1 = old_path.to_string();
        }
    }
    let cands = markdown::Resolver::new(cands);
    let notes = knowledge::notes_with_text(vault);
    let mut changed = 0;
    for (nid, npath, text) in notes {
        let path = if nid == id {
            old_path.to_string()
        } else {
            npath
        };
        let rewritten =
            markdown::rewrite_links(&text, new_title, |l| cands.resolve(l, &path) == Some(id));
        if let Some(new_text) = rewritten
            && step(|c| state::set_note_text(c, vault, &nid, &new_text)) > 0
        {
            changed += 1;
        }
    }
    if changed > 0 {
        info(format!(
            "Updated links in {changed} note{}.",
            if changed == 1 { "" } else { "s" }
        ));
        refresh_open_editor(vault);
    }
}

pub(super) fn refresh_open_editor(vault: &str) {
    let open = step(|c| {
        c.editor
            .as_ref()
            .map(|(v, n, e)| (v.clone(), n.clone(), e.clone()))
    });
    if let Some((v, n, ed)) = open
        && v == vault
    {
        let t = step(|c| c.replicas.get(&v).map(|r| r.note_text(&n)));
        if let Some(t) = t {
            ed.set_text(t, false);
        }
    }
}

/// Move an entry into `folder`, with the attachments only it uses: how many
/// went along.
pub fn move_entry(vault: &str, id: &str, folder: &str) -> Result<usize, String> {
    let e = state::step(|c| c.entry(vault, id)).ok_or("not found")?;
    let me = order::Child {
        path: e.path.clone(),
        entry: Some(e),
    };
    let Some(moved) = step(|c| move_into(c, vault, &me, folder))? else {
        return Ok(0);
    };
    state::ui().tree_rev.update(|v| *v += 1);
    links_updated(vault, moved.links);
    Ok(moved.files)
}

/// Where something moved, and what went with it.
struct Moved {
    path: String,
    /// How many attachments went along.
    files: usize,
    /// In how many notes links changed.
    links: usize,
}

/// Move `me` into `folder`, with the attachments only it uses; `None` if
/// it is there already.
fn move_into(
    c: &mut Core,
    vault: &str,
    me: &order::Child,
    folder: &str,
) -> Result<Option<Moved>, String> {
    if paths::parent(&me.path) == folder {
        return Ok(None);
    }
    if me.is_folder() && (folder == me.path || paths::is_within(folder, &me.path)) {
        return Err("A folder can't be moved into itself.".into());
    }
    let target = unique_path(c, vault, &paths::join(folder, paths::file_name(&me.path)));
    let m = match &me.entry {
        Some(e) if e.kind != EntryKind::Folder => attachments::Move::Entry {
            id: e.id.clone(),
            to: target.clone(),
        },
        _ => attachments::Move::Folder {
            from: me.path.clone(),
            to: target.clone(),
        },
    };
    let (files, links) = move_with_along(c, vault, &m);
    Ok(Some(Moved {
        path: target,
        files,
        links,
    }))
}

/// Where an entry dragged in the file tree lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spot {
    /// Into a folder ("" = the top of the vault), after what is there.
    Into(String),
    /// Just before or after the entry at this path, in its folder; folders
    /// stay above notes, so only next to one of the same kind.
    Before(String),
    After(String),
}

/// Move the entry at `path` (folders without an entry too) to `spot`. Its
/// place among its new siblings is kept in order keys ([`order`]).
pub fn place_entry(vault: &str, path: &str, spot: &Spot) -> Result<(), String> {
    let (folder, anchor) = match spot {
        Spot::Into(f) => (f.as_str(), None),
        Spot::Before(p) => (paths::parent(p), Some((p.as_str(), 0))),
        Spot::After(p) => (paths::parent(p), Some((p.as_str(), 1))),
    };
    let tree = step(|c| order::tree(&c.live_entries(vault)));
    let me = tree
        .get(paths::parent(path))
        .and_then(|l| l.iter().find(|c| c.path == path))
        .ok_or("not found")?;
    // Its kind in that folder, in order, with and without it.
    let kind: Vec<&order::Child> = tree
        .get(folder)
        .into_iter()
        .flatten()
        .filter(|c| c.is_folder() == me.is_folder())
        .collect();
    let others: Vec<&order::Child> = kind.iter().copied().filter(|c| c.path != path).collect();
    let at = match anchor {
        Some((p, after)) => others.iter().position(|c| c.path == p).ok_or("not found")? + after,
        None => others.len(),
    };
    // Already there, and staying there. An entry without a key just after
    // one with a key (a copy just made) is there only until another comes
    // between, so it takes a key all the same.
    let after_keyed = matches!(spot, Spot::After(p) if others.iter().any(|c| &c.path == p && c.order().is_some()));
    if kind.iter().position(|c| c.path == path) == Some(at)
        && (me.order().is_some() || !after_keyed)
    {
        return Ok(());
    }
    let moved = step(|c| -> Result<Option<Moved>, String> {
        let moved = move_into(c, vault, me, folder)?;
        if anchor.is_none() {
            return Ok(moved);
        }
        let keys: Vec<Option<&str>> = others.iter().map(|c| c.order()).collect();
        let place = order::place(&keys, at);
        let new_path = moved.as_ref().map_or(path, |m| m.path.as_str());
        let my_id = me.entry.as_ref().map(|e| e.id.as_str());
        let mut writes = vec![(folder_entry(c, vault, new_path, my_id), place.key)];
        for (i, key) in place.others {
            let o = others[i];
            let id = folder_entry(c, vault, &o.path, o.entry.as_ref().map(|e| e.id.as_str()));
            writes.push((id, key));
        }
        change_index(c, vault, |ix| {
            ix.set_order(writes.iter().map(|(id, k)| (id.as_str(), Some(k.as_str()))))
        });
        Ok(moved)
    })?;
    state::ui().tree_rev.update(|v| *v += 1);
    if let Some(m) = moved {
        if m.files > 0 {
            info(moved_message(m.files));
        }
        links_updated(vault, m.links);
    }
    Ok(())
}

/// Whether the entries directly in `folder` were put in order by hand.
pub fn has_custom_order(vault: &str, folder: &str) -> bool {
    step(|c| c.live_entries(vault))
        .iter()
        .any(|e| e.order.is_some() && paths::parent(&e.path) == folder)
}

/// Put the entries directly in `folder` back in A–Z order.
pub fn sort_folder(vault: &str, folder: &str) {
    let changed = step(|c| {
        let ids: Vec<String> = c
            .live_entries(vault)
            .into_iter()
            .filter(|e| e.order.is_some() && paths::parent(&e.path) == folder)
            .map(|e| e.id)
            .collect();
        change_index(c, vault, |ix| {
            ix.set_order(ids.iter().map(|id| (id.as_str(), None)))
        })
    });
    if changed {
        state::ui().tree_rev.update(|v| *v += 1);
    }
}

/// Move a folder that only exists implicitly (no folder entry).
pub fn rename_implicit_folder(vault: &str, old: &str, new_name: &str) -> Result<(), String> {
    let new_path =
        paths::normalize(&paths::join(paths::parent(old), new_name)).map_err(|e| e.to_string())?;
    if new_path == old {
        return Ok(());
    }
    let m = attachments::Move::Folder {
        from: old.to_string(),
        to: new_path,
    };
    let (_, links) = step(|c| move_with_along(c, vault, &m));
    state::ui().tree_rev.update(|v| *v += 1);
    links_updated(vault, links);
    Ok(())
}

pub fn trash(vault: &str, id: &str) {
    if step(|c| change_index(c, vault, |ix| ix.trash(id, now()))) {
        state::ui().tree_rev.update(|v| *v += 1);
        info("Moved to trash.");
    }
}

pub fn trash_folder(vault: &str, folder: &str) {
    if step(|c| change_index(c, vault, |ix| ix.trash_folder(folder, now()))) {
        state::ui().tree_rev.update(|v| *v += 1);
        info("Folder moved to trash.");
    }
}

pub fn restore(vault: &str, id: &str) {
    if step(|c| change_index(c, vault, |ix| ix.restore(id))) {
        state::ui().tree_rev.update(|v| *v += 1);
        success("Restored.");
    }
}

/// Move an entry to the trash without saying so (the caller does).
pub fn trash_quietly(vault: &str, id: &str) {
    if step(|c| change_index(c, vault, |ix| ix.trash(id, now()))) {
        state::ui().tree_rev.update(|v| *v += 1);
    }
}

/// Delete an entry for good on the server, then in the index: marked
/// while the server keeps it (it can be undone, [`undo_purge`]), removed if
/// nothing of it is there (a folder, or gone already).
async fn purge_entry(vault: &str, id: &str) -> Result<(), api::Error> {
    let entry = step(|c| c.replicas.get(vault).and_then(|r| r.index.get(id)));
    if entry.as_ref().is_some_and(|e| e.purged.is_some()) {
        return Ok(());
    }
    let r = match entry.map(|e| e.kind) {
        Some(EntryKind::Attachment) => api::delete(&format!("/vaults/{vault}/attachments/{id}"))
            .await
            .map(|()| true),
        Some(EntryKind::Note) => api::delete(&format!("/vaults/{vault}/objects/{id}"))
            .await
            .map(|()| true),
        _ => Ok(false),
    };
    match r {
        Ok(true) => step(|c| change_index(c, vault, |ix| ix.mark_purged([id], now()))),
        Ok(false) | Err(api::Error { status: 404, .. }) => {
            step(|c| change_index(c, vault, |ix| ix.remove(id)))
        }
        Err(e) => return Err(e),
    };
    state::ui().tree_rev.update(|v| *v += 1);
    Ok(())
}

/// Like [`purge`], but offline (or with the server away) it just waits:
/// `false`, nothing said.
pub async fn purge_quietly(vault: &str, id: &str) -> bool {
    match purge_entry(vault, id).await {
        Ok(()) => true,
        Err(e) if e.is_offline() => false,
        Err(e) => {
            error(e.message);
            false
        }
    }
}

/// How long deleting something for good can be undone, as said to people
/// ("30 days"), if it can.
pub fn purge_undo_period() -> Option<String> {
    match state::ui()
        .server
        .with_untracked(|s| s.as_ref().map(|s| s.purge_undo_days))
        .unwrap_or(0)
    {
        0 => None,
        1 => Some("1 day".into()),
        n => Some(format!("{n} days")),
    }
}

/// Undo deleting an entry for good, while the server still keeps it (the
/// vault's owner and admins): it is back in the trash.
pub async fn undo_purge(vault: &str, id: &str) -> bool {
    let kind = step(|c| c.replicas.get(vault).and_then(|r| r.index.get(id)))
        .filter(|e| e.purged.is_some())
        .map(|e| e.kind);
    let path = match kind {
        Some(EntryKind::Attachment) => format!("/vaults/{vault}/attachments/{id}/restore"),
        Some(EntryKind::Note) => format!("/vaults/{vault}/objects/{id}/restore"),
        _ => return false,
    };
    match api::post_empty::<()>(&path).await {
        Ok(()) => {
            step(|c| change_index(c, vault, |ix| ix.unmark_purged(id)));
            state::ui().tree_rev.update(|v| *v += 1);
            success("Back in the trash.");
            true
        }
        Err(e) if e.status == 404 => {
            error("This can't be undone any more: it is gone for good.");
            false
        }
        Err(e) => {
            error(e.message);
            false
        }
    }
}

/// Entries deleted for good stay in the index (marked) while the server
/// keeps their data; once their undo period is over and the server let go
/// of it, the vault's owner or an admin drops them. Called once a vault is
/// caught up; asks the server only when there are such entries.
pub async fn forget_erased(vault: &str) {
    let days = state::ui()
        .server
        .with_untracked(|s| s.as_ref().map(|s| s.purge_undo_days))
        .unwrap_or(0) as i64;
    let over = now() - days * 24 * 3600 * 1000;
    let due: Vec<String> = step(|c| {
        if !c.can_administer(vault) {
            return vec![];
        }
        c.replicas
            .get(vault)
            .map(|r| {
                r.index
                    .entries()
                    .into_iter()
                    .filter(|e| e.purged.is_some_and(|at| at <= over))
                    .map(|e| e.id)
                    .collect()
            })
            .unwrap_or_default()
    });
    if due.is_empty() {
        return;
    }
    let Ok(kept) = api::get::<Vec<PurgedItem>>(&format!("/vaults/{vault}/purged")).await else {
        return;
    };
    let gone: Vec<String> = due
        .into_iter()
        .filter(|id| !kept.iter().any(|k| &k.id == id))
        .collect();
    if gone.is_empty() {
        return;
    }
    step(|c| {
        for id in &gone {
            change_index(c, vault, |ix| ix.remove(id));
        }
    });
    state::ui().tree_rev.update(|v| *v += 1);
}

/// The attachments note `id` links to, as `(id, path, only here)`: whether
/// no other note of the vault links to it too.
pub fn linked_attachments(c: &Core, vault: &str, id: &str) -> Vec<(String, String, bool)> {
    let Some(r) = c.replicas.get(vault) else {
        return vec![];
    };
    let live = c.live_entries(vault);
    let cands = markdown::Resolver::new(
        live.iter()
            .filter(|e| e.kind != EntryKind::Folder)
            .map(|e| (e.id.clone(), e.path.clone()))
            .collect(),
    );
    let Some(me) = live.iter().find(|e| e.id == id) else {
        return vec![];
    };
    let mine = markdown::linked_ids(&r.note_text(id), &me.path, &cands);
    let others: BTreeSet<String> = live
        .iter()
        .filter(|e| e.kind == EntryKind::Note && e.id != id)
        .flat_map(|e| markdown::linked_ids(&r.note_text(&e.id), &e.path, &cands))
        .collect();
    mine.into_iter()
        .filter_map(|a| {
            let e = live
                .iter()
                .find(|e| e.id == a && e.kind == EntryKind::Attachment)?;
            Some((a.clone(), e.path.clone(), !others.contains(&a)))
        })
        .collect()
}

/// Move a note or drawing, or a folder with everything in it, to another
/// vault ([`moving`]): the copies there first, then — once the server has
/// them — the originals go: deleted for good from the quick notes, to the
/// trash of a vault. A drawing's copy replaces its original, which the
/// server deletes for good once the copy is stored (so the copy needs no
/// room under a drawings limit). History, comments and shares stay with the
/// originals. Returns the copies' ids by the originals'.
pub async fn move_to_vault(
    from: &str,
    what: &What,
    to: &str,
    folder: &str,
    name: &str,
) -> Result<HashMap<String, String>, String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err("Give it a name without '/'.".into());
    }
    if from == to {
        return Err("Pick another vault.".into());
    }
    let (writable, into_quick, online, catching_up) = step(|c| {
        (
            c.can_write(from) && c.can_write(to),
            c.is_quick_notes(to),
            c.socket.as_ref().is_some_and(|s| s.is_ready()),
            // The copy would lack edits on their way; and its name is
            // picked among what the other vault has.
            c.catching_up(from) || c.catching_up(to),
        )
    });
    if !writable || into_quick {
        return Err("You can't move notes there.".into());
    }
    if !online {
        return Err("Moving to another vault needs the server: try again once online.".into());
    }
    if catching_up {
        return Err(
            "Some of it hasn't arrived from the server yet: try again in a moment.".to_string(),
        );
    }
    let plan = step(|c| match c.replicas.get(from) {
        Some(r) => moving::plan(r, what),
        None => Err(Unmovable::Gone),
    })
    .map_err(|e| match (e, what) {
        (Unmovable::Gone, What::Note(_)) => "That note is gone.".to_string(),
        (Unmovable::Gone, What::Folder(_)) => "That folder is gone.".to_string(),
        (Unmovable::Loading, _) => {
            "Some of it hasn't arrived from the server yet: try again in a moment.".to_string()
        }
        (Unmovable::NeedsNewerApp, _) => format!(
            "It holds things a newer version of notekpr added: {} to move it.",
            crate::desktop::get_newer()
        ),
    })?;
    // The drawings need room there (each vault holds so many).
    let (count, limit) = crate::drawings::usage(to);
    if plan.drawings() > 0
        && let Some(max) = limit.max()
        && count + plan.drawings() as u64 > max
    {
        return Err(format!(
            "{} has no room for {}: {}",
            step(|c| c.vault_name(to)),
            if plan.drawings() == 1 {
                "the drawing".to_string()
            } else {
                format!("{} drawings", plan.drawings())
            },
            notekpr_core::drawings::full_message(limit)
        ));
    }
    let placed = step(|c| match c.replicas.get(to) {
        Some(r) => plan.place(r, folder, name).map_err(|e| e.to_string()),
        None => Err("That vault hasn't loaded yet.".to_string()),
    })?;
    // The copies: folders, files (downloaded and uploaded again), notes.
    let mut ids = HashMap::new();
    let mut made = Vec::new();
    for copy in &placed.copies {
        let id = match copy.kind {
            EntryKind::Folder => step(|c| new_folder_at(c, to, &copy.path)),
            EntryKind::Attachment => {
                let uploaded = match attachment_bytes(from, &copy.from).await {
                    Some(bytes) => upload_file(to, &copy.path, &bytes).await,
                    None => None,
                };
                let Some((id, _)) = uploaded else {
                    // Nothing half moved: what was made there goes again.
                    step(|c| {
                        change_index(c, to, |ix| {
                            ix.trash_all(made.iter().map(String::as_str), now())
                        })
                    });
                    state::ui().tree_rev.update(|v| *v += 1);
                    return Err("A file could not be copied, so nothing moved.".into());
                };
                id
            }
            EntryKind::Note => step(|c| new_note_at(c, to, &copy.path, &copy.text)),
            EntryKind::Drawing => step(|c| {
                // Showing the copies of its pictures, made before it.
                let scene = notekpr_core::moving::relinked(copy, |old| ids.get(old).cloned());
                new_drawing_at(c, to, &copy.path, &scene)
            }),
        };
        step(|c| {
            if let Some(icon) = &copy.icon {
                change_index(c, to, |ix| ix.set_icon(&id, Some(icon)));
            }
            if let Some(p) = &copy.picture {
                change_index(c, to, |ix| ix.set_picture(&id, p));
            }
            if let Some(key) = &copy.order {
                change_index(c, to, |ix| {
                    ix.set_order([(id.as_str(), Some(key.as_str()))])
                });
            }
        });
        made.push(id.clone());
        ids.insert(copy.from.clone(), id);
    }
    state::ui().tree_rev.update(|v| *v += 1);
    // The originals go once the server has the copies.
    let notes: Vec<&String> = placed
        .copies
        .iter()
        .filter(|c| matches!(c.kind, EntryKind::Note | EntryKind::Drawing))
        .filter_map(|c| ids.get(&c.from))
        .collect();
    let mut stored = false;
    for _ in 0..150 + 10 * notes.len() {
        stored = step(|c| {
            let (Some(r), Some(o)) = (c.replicas.get(to), c.outboxes.get(to)) else {
                return false;
            };
            notes.iter().all(|n| !o.unconfirmed(r, n)) && !o.unconfirmed(r, INDEX_OBJECT_ID)
        });
        if stored {
            break;
        }
        util::sleep(100).await;
    }
    if !stored {
        return Err(
            "The copy isn't on the server yet, so the original stays: remove it once the copy is synced."
                .into(),
        );
    }
    let quick = step(|c| c.is_quick_notes(from));
    step(|c| {
        change_index(c, from, |ix| {
            ix.trash_all(plan.trash.iter().map(String::as_str), now())
        })
    });
    state::ui().tree_rev.update(|v| *v += 1);
    if quick {
        crate::quick::purge_deleted().await;
    }
    Ok(ids)
}

/// Delete a trashed entry for good: the vault's owner and admins only. The
/// server keeps it a while ([`purge_undo_period`]), so it can be undone.
/// Returns whether it is gone.
pub async fn purge(vault: &str, id: &str) -> bool {
    match purge_entry(vault, id).await {
        Ok(()) => true,
        Err(e) => {
            error(e.message);
            false
        }
    }
}

pub async fn empty_trash(vault: &str) {
    let ids: Vec<String> = step(|c| {
        c.replicas.get(vault).map(|r| {
            r.index
                .entries()
                .into_iter()
                .filter(|e| e.in_trash())
                .map(|e| e.id)
                .collect()
        })
    })
    .unwrap_or_default();
    for id in ids {
        if !purge(vault, &id).await {
            return;
        }
    }
    success("Trash emptied.");
}

pub fn toggle_favorite(vault: &str, note: &str) {
    step(|c| {
        let key = (vault.to_string(), note.to_string());
        if let Some(i) = c.prefs.favorites.iter().position(|f| f == &key) {
            c.prefs.favorites.remove(i);
        } else {
            c.prefs.favorites.push(key);
        }
        state::save_prefs(c);
    });
}

pub fn is_favorite(vault: &str, note: &str) -> bool {
    step(|c| {
        c.prefs
            .favorites
            .iter()
            .any(|(v, n)| v == vault && n == note)
    })
}

/// Follow a wiki link; create the note if it doesn't exist yet.
/// Go to a heading of a note being opened (`[[Note#Heading]]`): the caret
/// in the editor, or the heading in reading view. Retries briefly while the
/// note's view is still being set up.
pub fn jump_to_heading(vault: String, note: String, heading: String) {
    fn attempt(vault: String, note: String, heading: String, left: u32) {
        if try_jump(&vault, &note, &heading) || left == 0 {
            return;
        }
        util::set_timeout(100, move || attempt(vault, note, heading, left - 1));
    }
    util::set_timeout(50, move || attempt(vault, note, heading, 20));
}

fn try_jump(vault: &str, note: &str, heading: &str) -> bool {
    if state::current_route().note() != Some((vault, note)) {
        return false;
    }
    let text = step(|c| c.replicas.get(vault).map(|r| r.note_text(note))).unwrap_or_default();
    let want = heading.to_lowercase();
    let outline = knowledge::outline(vault, note, &text);
    let Some(i) = outline
        .iter()
        .position(|(_, t, _)| t.trim().to_lowercase() == want)
    else {
        return true; // no such heading: stay at the top
    };
    if state::ui().mode.get_untracked() == state::ViewMode::Reading {
        return match util::document().query_selector(&format!("article.reading [data-h=\"{i}\"]")) {
            Ok(Some(el)) => {
                el.scroll_into_view();
                true
            }
            _ => false,
        };
    }
    let ed = step(|c| {
        c.editor
            .as_ref()
            .filter(|(v, n, _)| v == vault && n == note)
            .map(|(_, _, e)| e.clone())
    });
    match ed {
        Some(ed) => {
            let off = outline[i].2;
            ed.focus();
            ed.set_selection(off, off);
            true
        }
        None => false,
    }
}

pub fn open_wiki(vault: &str, target: &str, from_path: &str) {
    let (name, heading) = match target.split_once('#') {
        Some((n, h)) => (n.trim(), Some(h.trim()).filter(|h| !h.is_empty())),
        None => (target.trim(), None),
    };
    if name.is_empty() {
        if let (Some(h), Some((v, n))) = (heading, state::current_route().note()) {
            jump_to_heading(v.to_string(), n.to_string(), h.to_string());
        }
        return;
    }
    if let Some(id) = knowledge::resolve_target(vault, name, from_path) {
        match state::step(|c| c.entry(vault, &id)).map(|e| e.kind) {
            Some(EntryKind::Attachment) => open_attachment(vault, &id),
            _ => {
                if state::current_route().note() != Some((vault, id.as_str())) {
                    navigate(Route::Note(vault.to_string(), id.clone()));
                }
                if let Some(h) = heading {
                    jump_to_heading(vault.to_string(), id, h.to_string());
                }
            }
        }
        return;
    }
    let (folder, title) = if name.contains('/') {
        (
            paths::parent(name).to_string(),
            paths::title(name).to_string(),
        )
    } else {
        (
            paths::parent(from_path).to_string(),
            paths::title(name).to_string(),
        )
    };
    let v = vault.to_string();
    leptos::task::spawn_local(async move {
        if let Some(id) = create_note_with(&v, &folder, &title, "").await {
            navigate(Route::Note(v, id));
        }
    });
}
