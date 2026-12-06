//! Encrypted per-user preferences (synced) and local UI preferences.

use super::*;

// ------------------------------------------------------------------ prefs

/// Choices made here and not saved yet: on a merge with another device's
/// preferences, these win.
#[derive(Clone, Debug, Default)]
pub(super) struct Unsaved {
    pub default_width: bool,
    /// Notes whose own width was set or removed.
    pub widths: BTreeSet<String>,
}

thread_local! {
    static UNSAVED: RefCell<Unsaved> = RefCell::default();
}

// ------------------------------------------------------------------ note width

/// How wide notes are by default: the same on all devices if chosen so,
/// else `local`, this browser's (`UiPrefs::note_width`).
pub fn default_width(c: &Core, local: NoteWidth) -> NoteWidth {
    c.prefs.note_width.unwrap_or(local)
}

/// The width `note` was given (`None`: it uses the default).
pub fn own_width(c: &Core, note: &str) -> Option<NoteWidth> {
    crate::width::own(&c.prefs.note_widths, note)
}

/// How wide `note` is shown (`local` as in [`default_width`]).
pub fn note_width(c: &Core, local: NoteWidth, note: &str) -> NoteWidth {
    own_width(c, note).unwrap_or_else(|| default_width(c, local))
}

/// Give `note` a width of its own (synced, only for us), or `None` to use
/// the default again.
pub fn set_note_width(c: &mut Core, note: &str, width: Option<NoteWidth>) {
    if own_width(c, note) == width {
        return;
    }
    crate::width::set_own(&mut c.prefs.note_widths, note, width);
    UNSAVED.with_borrow_mut(|u| u.widths.insert(note.to_string()));
    save_prefs(c);
}

/// Change the default width: this browser's, and all devices' if they share it.
pub fn set_default_width(c: &mut Core, width: NoteWidth) {
    set_ui_prefs(|p| p.note_width = width);
    if c.prefs.note_width.is_some_and(|w| w != width) {
        c.prefs.note_width = Some(width);
        UNSAVED.with_borrow_mut(|u| u.default_width = true);
        save_prefs(c);
    }
}

/// Use the same default width on all devices (this browser's, from now on),
/// or let each browser have its own again (this one keeps the shared one).
pub fn share_default_width(c: &mut Core, on: bool) {
    let local = ui().ui_prefs.with_untracked(|p| p.note_width);
    if on == c.prefs.note_width.is_some() {
        return;
    }
    if on {
        c.prefs.note_width = Some(local);
    } else if let Some(w) = c.prefs.note_width.take() {
        set_ui_prefs(|p| p.note_width = w);
    }
    UNSAVED.with_borrow_mut(|u| u.default_width = true);
    save_prefs(c);
}

pub(super) async fn load_prefs() {
    let Ok(blob) = api::get::<PrefsBlob>("/me/prefs").await else {
        return;
    };
    step(|c| {
        offline::note(c, |b| b.prefs = Some(blob.clone()));
        apply_prefs(c, &blob);
    });
}

pub(super) fn apply_prefs(c: &mut Core, blob: &PrefsBlob) {
    let uid = c.user_id.clone();
    let local = storage::prefs_copy(&uid);
    let open = |c: &Core, ct: &[u8]| {
        let pt = c.account.as_ref()?.open_private(&c.user_id, ct).ok()?;
        serde_json::from_slice::<Prefs>(&pt).ok()
    };
    let server = blob.ciphertext.as_deref().and_then(|ct| open(c, ct));
    let mine = local.as_deref().and_then(|ct| open(c, ct));
    let choice = choose_prefs(server, mine);
    c.prefs_version = blob.version;
    if let Some(p) = choice.prefs {
        c.prefs = p;
    }
    // This browser's copy is what it uses: the server's with whom this
    // browser trusts kept in it ([`keep_trust`]), never the server's as
    // sent, which may trust someone else (a key accepted on another device
    // is asked about here again).
    if choice.from_server
        && let Some(acct) = c.account.as_ref()
        && let Ok(pt) = serde_json::to_vec(&c.prefs)
    {
        storage::set_prefs_copy(&uid, &acct.seal_private(&uid, &pt));
    }
    if choice.rolled_back {
        util::warn("the server sent settings older than this browser's; keeping these");
        save_prefs(c);
    }
    if choice.lacked_trust {
        util::warn("the server sent settings without keys this browser had seen; keeping them");
        save_prefs(c);
    }
    ui().prefs_rev.update(|v| *v += 1);
}

/// Which preferences to use: the server's, or this browser's copy.
#[derive(Debug, PartialEq)]
pub(super) struct PrefsChoice {
    pub prefs: Option<Prefs>,
    pub from_server: bool,
    /// The server's copy is older than this browser's: it was not used.
    pub rolled_back: bool,
    /// The server's copy was used, but lacked whom this browser trusts,
    /// which was kept: save it again.
    pub lacked_trust: bool,
}

/// The newer copy wins (by the counter inside the encryption): the server
/// can't hand out an older one in place of what this browser saw [W-M10].
/// But an older copy one of our apps saved again is newer by then: so the
/// pins, vault roots and log heads this browser has are kept whatever copy
/// wins ([`keep_trust`]).
pub(super) fn choose_prefs(server: Option<Prefs>, mine: Option<Prefs>) -> PrefsChoice {
    match (server, mine) {
        (Some(s), Some(m)) if s.counter < m.counter => PrefsChoice {
            prefs: Some(m),
            from_server: false,
            rolled_back: true,
            lacked_trust: false,
        },
        (Some(mut s), m) => {
            let lacked_trust = m.is_some_and(|m| keep_trust(&mut s, &m));
            PrefsChoice {
                prefs: Some(s),
                from_server: true,
                rolled_back: false,
                lacked_trust,
            }
        }
        (None, m) => PrefsChoice {
            prefs: m,
            from_server: false,
            rolled_back: false,
            lacked_trust: false,
        },
    }
}

/// Keep in `theirs` whom `mine` trusts: pins, vault roots and log heads are
/// never dropped, changed or taken back by another copy
/// (`notekpr_sync::members::keep_known`). `true`: `theirs` lacked some.
pub(super) fn keep_trust(theirs: &mut Prefs, mine: &Prefs) -> bool {
    use notekpr_sync::members::{keep_heads, keep_known};
    let pins = keep_known(&mut theirs.pins, &mine.pins);
    let roots = keep_known(&mut theirs.share_roots, &mine.share_roots);
    let heads = keep_heads(&mut theirs.log_heads, &mine.log_heads);
    let pq = keep_known(&mut theirs.pq_pins, &mine.pq_pins);
    let at = match (mine.hybrid_seen_at, theirs.hybrid_seen_at) {
        (0, x) | (x, 0) => x,
        (a, b) => a.min(b),
    };
    let seen = (mine.kem_seen && !theirs.kem_seen)
        || (mine.hybrid_seen && !theirs.hybrid_seen)
        || at != theirs.hybrid_seen_at;
    theirs.kem_seen |= mine.kem_seen;
    theirs.hybrid_seen |= mine.hybrid_seen;
    theirs.hybrid_seen_at = at;
    let mut off = false;
    for id in &mine.public_links_off {
        if !theirs.public_links_off.contains(id) {
            theirs.public_links_off.push(id.clone());
            off = true;
        }
    }
    pins || roots || heads || off || pq || seen
}

/// Save the preferences soon (changes come in bursts).
pub fn save_prefs(c: &Core) {
    ui().prefs_rev.update(|v| *v += 1);
    c.prefs_save.run(1500, || {
        leptos::task::spawn_local(async {
            for _ in 0..3 {
                let req = step(|c| {
                    let acct = c.account.as_ref()?;
                    c.prefs.counter += 1;
                    let pt = serde_json::to_vec(&c.prefs).ok()?;
                    Some(PutPrefsRequest {
                        ciphertext: acct.seal_private(&c.user_id, &pt),
                        expected_version: c.prefs_version,
                    })
                });
                let Some(req) = req else { return };
                match api::put::<_, PrefsBlob>("/me/prefs", &req).await {
                    Ok(b) => {
                        let uid = step(|c| {
                            c.prefs_version = b.version;
                            c.user_id.clone()
                        });
                        storage::set_prefs_copy(&uid, &req.ciphertext);
                        UNSAVED.take();
                        return;
                    }
                    Err(e) if e.status == 409 => {
                        // Changed on another device: merge and retry.
                        let mine = step(|c| c.prefs.clone());
                        load_prefs().await;
                        let unsaved = UNSAVED.with_borrow(Unsaved::clone);
                        step(|c| merge_prefs(&mut c.prefs, mine, &unsaved));
                    }
                    Err(_) => return,
                }
            }
        });
    });
}

/// Merge our preferences into `theirs`, saved meanwhile on another device:
/// lists are joined, and what was changed here and not saved yet wins.
pub(super) fn merge_prefs(theirs: &mut Prefs, mine: Prefs, unsaved: &Unsaved) {
    // Whom we trust: ours, the latest, never dropped or changed.
    keep_trust(theirs, &mine);
    for f in mine.favorites {
        if !theirs.favorites.contains(&f) {
            theirs.favorites.push(f);
        }
    }
    // Read here or there: read.
    theirs.mentions.merge(&mine.mentions);
    for v in mine.owner_hints_hidden {
        if !theirs.owner_hints_hidden.contains(&v) {
            theirs.owner_hints_hidden.push(v);
        }
    }
    theirs.counter = theirs.counter.max(mine.counter);
    let mut recent = mine.recent;
    for r in theirs.recent.drain(..) {
        if !recent.contains(&r) {
            recent.push(r);
        }
    }
    recent.truncate(30);
    theirs.recent = recent;
    theirs.recent_pictures = latest_first(
        mine.recent_pictures,
        &theirs.recent_pictures,
        RECENT_PICTURES,
    );
    theirs.recent_icons = latest_first(mine.recent_icons, &theirs.recent_icons, RECENT_ICONS);
    if unsaved.default_width {
        theirs.note_width = mine.note_width;
    }
    // Ours go first, as the latest choices; removed ones stay removed.
    let changed = |n: &String| unsaved.widths.contains(n);
    theirs.note_widths.retain(|(n, _)| !changed(n));
    let ours = mine.note_widths.into_iter().filter(|(n, _)| changed(n));
    theirs.note_widths.splice(0..0, ours);
    theirs.note_widths.truncate(crate::width::MAX_OWN);
}

/// How many recent pictures are offered again.
pub const RECENT_PICTURES: usize = 12;
/// How many recent emojis.
pub const RECENT_ICONS: usize = 24;

/// `mine` (the latest) and then those of `theirs` not among them, at most
/// `max`.
fn latest_first(mut mine: Vec<String>, theirs: &[String], max: usize) -> Vec<String> {
    for t in theirs {
        if !mine.contains(t) {
            mine.push(t.clone());
        }
    }
    mine.truncate(max);
    mine
}

/// Remember `p` as the latest picture given to a note or folder.
pub fn used_picture(c: &mut Core, p: &Picture) {
    let id = p.id();
    if c.prefs.recent_pictures.first() != Some(&id) {
        c.prefs.recent_pictures = latest_first(vec![id], &c.prefs.recent_pictures, RECENT_PICTURES);
        save_prefs(c);
    }
}

/// Remember `emoji` as the latest picked as an icon.
pub fn used_icon(c: &mut Core, emoji: &str) {
    if c.prefs.recent_icons.first().map(String::as_str) != Some(emoji) {
        c.prefs.recent_icons =
            latest_first(vec![emoji.to_string()], &c.prefs.recent_icons, RECENT_ICONS);
        save_prefs(c);
    }
}

/// The pictures given to notes and folders lately, the latest first: those
/// an entry of a vault here still has.
pub fn recent_pictures(c: &Core) -> Vec<Picture> {
    let wanted = &c.prefs.recent_pictures;
    if wanted.is_empty() {
        return vec![];
    }
    let mut found: BTreeMap<String, Picture> = BTreeMap::new();
    for r in c.replicas.values() {
        for e in r.index.entries() {
            if let Some(p) = e.picture {
                let id = p.id();
                if wanted.contains(&id) {
                    found.entry(id).or_insert(p);
                }
            }
        }
        if found.len() == wanted.len() {
            break;
        }
    }
    wanted.iter().filter_map(|id| found.remove(id)).collect()
}

/// Stop suggesting another owner for `vault` (on every device).
pub fn hide_owner_hint(c: &mut Core, vault: &str) {
    if !c.prefs.owner_hints_hidden.iter().any(|v| v == vault) {
        c.prefs.owner_hints_hidden.push(vault.to_string());
        save_prefs(c);
    }
}

pub fn set_ui_prefs(f: impl FnOnce(&mut UiPrefs)) {
    let ui = ui();
    ui.ui_prefs.update(|p| {
        f(p);
        storage::set_ui_prefs(p);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs(counter: u64, pin: Option<&str>) -> Prefs {
        let mut p = Prefs {
            counter,
            ..Default::default()
        };
        if let Some(fp) = pin {
            p.pins.insert("bob".into(), fp.into());
        }
        p
    }

    #[test]
    fn an_older_copy_from_the_server_is_not_used() {
        // The server replays settings from before Bob's key was pinned.
        let c = choose_prefs(Some(prefs(3, None)), Some(prefs(5, Some("AAAA"))));
        assert!(c.rolled_back && !c.from_server);
        assert_eq!(c.prefs.unwrap().pins["bob"], "AAAA");
        // Newer from another device: used.
        let c = choose_prefs(Some(prefs(6, Some("AAAA"))), Some(prefs(5, None)));
        assert!(c.from_server && !c.rolled_back);
        // A fresh browser has nothing to compare with.
        let c = choose_prefs(Some(prefs(1, None)), None);
        assert!(c.from_server);
        // Nothing on the server (yet): keep ours.
        let c = choose_prefs(None, Some(prefs(2, Some("AAAA"))));
        assert!(!c.from_server && !c.rolled_back && c.prefs.is_some());
    }

    /// An older copy one of our apps saved again (so with a newer counter)
    /// is used, but never makes this browser forget or change whom it
    /// trusts: pins, vault roots, log heads.
    #[test]
    fn a_newer_copy_keeps_whom_this_browser_trusts() {
        let mut mine = prefs(5, Some("AAAA"));
        mine.share_roots.insert("v".into(), "alice".into());
        mine.log_heads.insert(
            "v".into(),
            notekpr_sync::members::LogHead {
                seq: 4,
                hash: vec![1; 32],
            },
        );
        let mut laundered = prefs(6, None);
        laundered.favorites.push(("v".into(), "n".into()));
        let c = choose_prefs(Some(laundered), Some(mine.clone()));
        assert!(c.from_server && c.lacked_trust);
        let p = c.prefs.unwrap();
        assert_eq!(p.pins["bob"], "AAAA");
        assert_eq!(p.share_roots["v"], "alice");
        assert_eq!(p.log_heads["v"].seq, 4);
        assert_eq!(p.favorites.len(), 1, "the rest is the newer copy's");
        // A different key for Bob: ours stays.
        let c = choose_prefs(Some(prefs(7, Some("BBBB"))), Some(prefs(5, Some("AAAA"))));
        assert_eq!(c.prefs.unwrap().pins["bob"], "AAAA");
        // Nothing lacking: nothing to save again.
        let c = choose_prefs(Some(prefs(7, Some("AAAA"))), Some(prefs(5, Some("AAAA"))));
        assert!(!c.lacked_trust);
    }

    #[test]
    fn a_merge_keeps_the_widths_chosen_here() {
        let w = NoteWidth::new;
        // Another device saved meanwhile: its own widths, a shared default.
        let mut theirs = Prefs {
            note_width: Some(w(30.0)),
            note_widths: vec![
                ("x".into(), w(20.0)),
                ("a".into(), w(90.0)),
                ("b".into(), w(10.0)),
            ],
            ..Default::default()
        };
        // Here: "a" was made wide, "b" uses the default again, "c" is new.
        let mine = Prefs {
            note_widths: vec![
                ("c".into(), w(60.0)),
                ("a".into(), NoteWidth::WIDE),
                ("y".into(), w(5.0)),
            ],
            ..Default::default()
        };
        let unsaved = Unsaved {
            widths: ["a", "b", "c"].map(String::from).into(),
            ..Default::default()
        };
        merge_prefs(&mut theirs, mine.clone(), &unsaved);
        assert_eq!(
            theirs.note_widths,
            [
                ("c".into(), w(60.0)),
                ("a".into(), NoteWidth::WIDE),
                ("x".into(), w(20.0))
            ],
            "ours first, theirs kept; what we didn't change of ours (y) isn't brought back"
        );
        assert_eq!(
            theirs.note_width,
            Some(w(30.0)),
            "their default: not changed here"
        );
        // Turning the shared default off here wins too.
        let unsaved = Unsaved {
            default_width: true,
            ..Default::default()
        };
        merge_prefs(&mut theirs, mine, &unsaved);
        assert_eq!(theirs.note_width, None);
    }

    #[test]
    fn recent_icons_and_pictures_merge_the_latest_first() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut theirs = Prefs {
            recent_pictures: ids(&["b", "x"]),
            recent_icons: ids(&["🌱"]),
            ..Default::default()
        };
        let mine = Prefs {
            recent_pictures: ids(&["a", "b"]),
            recent_icons: ids(&["🍅", "🌱"]),
            ..Default::default()
        };
        merge_prefs(&mut theirs, mine, &Unsaved::default());
        assert_eq!(theirs.recent_pictures, ids(&["a", "b", "x"]));
        assert_eq!(theirs.recent_icons, ids(&["🍅", "🌱"]));
        let many: Vec<String> = (0..20).map(|i| i.to_string()).collect();
        let kept = latest_first(ids(&["new"]), &many, RECENT_PICTURES);
        assert_eq!((kept.len(), kept[0].as_str()), (RECENT_PICTURES, "new"));
    }
}
