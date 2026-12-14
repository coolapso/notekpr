//! Names and paths in the Markdown folder: what is never synced, what is
//! safe on every system, and how file systems compare names.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use notekpr_core::doc::EntryKind;
use notekpr_core::paths;

use crate::folder_claim;
use crate::fsutil;
use crate::ui;

use super::FileRecord;

/// What a file system ignores when it compares names: case (macOS and
/// Windows defaults), and how accents are written (macOS: "é" composed or as
/// "e" plus a separate mark is one name, and listings may give either).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fold {
    pub case: bool,
    pub unicode: bool,
}

/// Comparison key of a path on a file system ignoring `fold`.
pub(super) fn fold_key(fold: Fold, p: &str) -> String {
    let p = if fold.unicode {
        paths::nfc(p)
    } else {
        p.to_string()
    };
    if fold.case { p.to_lowercase() } else { p }
}

/// Whether `dir` is on a case-insensitive file system: create a lower-case
/// probe file and look for it under its upper-case name.
pub fn is_case_insensitive(dir: &Path) -> std::io::Result<bool> {
    let probe = fsutil::temp_path(dir);
    fsutil::create_private_file(&probe, b"")?;
    let upper = probe
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| dir.join(n.to_uppercase()));
    let found = upper.is_some_and(|u| u.symlink_metadata().is_ok());
    let _ = std::fs::remove_file(&probe);
    Ok(found)
}

/// Whether `dir` treats differently written accents as one name (macOS):
/// create a probe with a composed "é" and look for it decomposed.
pub fn is_unicode_insensitive(dir: &Path) -> std::io::Result<bool> {
    let base = fsutil::temp_path(dir);
    let name = base.file_name().and_then(|n| n.to_str()).unwrap_or("probe");
    let probe = dir.join(format!("{name}-\u{e9}"));
    fsutil::create_private_file(&probe, b"")?;
    let found = dir
        .join(format!("{name}-e\u{301}"))
        .symlink_metadata()
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    Ok(found)
}

/// Where each live note and attachment goes on disk, relative to the vault
/// folder. Normally its path; on a case-insensitive file system, entries
/// whose paths differ only in case would share one file (and overwrite each
/// other), so all but one get a distinct name (`idea 2.md`). Entries already
/// on disk stay where they are.
pub(super) fn assign_disk_paths(
    live: &BTreeMap<String, (String, notekpr_core::doc::Entry)>,
    files: &BTreeMap<String, FileRecord>,
    fold: Fold,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut used = BTreeSet::new();
    let mut entries: Vec<(&String, &String)> = live
        .iter()
        .filter(|(_, (_, e))| e.kind != EntryKind::Folder)
        .map(|(id, (p, _))| (id, p))
        .collect();
    entries.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)));
    for (id, p) in &entries {
        if let Some(r) = files.get(*id)
            && r.path == **p
            && used.insert(fold_key(fold, r.disk()))
        {
            out.insert((*id).clone(), r.disk().to_string());
        }
    }
    let all: BTreeSet<String> = entries.iter().map(|(_, p)| fold_key(fold, p)).collect();
    let mut clashing = Vec::new();
    for (id, p) in &entries {
        if out.contains_key(*id) {
            continue;
        }
        if used.insert(fold_key(fold, p)) {
            out.insert((*id).clone(), (*p).clone());
        } else {
            clashing.push((*id, *p));
        }
    }
    for (id, p) in clashing {
        let d = paths::unique(p, |q| {
            let k = fold_key(fold, q);
            used.contains(&k) || all.contains(&k)
        });
        used.insert(fold_key(fold, &d));
        out.insert(id.clone(), d);
    }
    out
}

/// Names the mirror never syncs: dotfiles and dot-directories (`.git`,
/// `.obsidian`, `.trash`, our temporary files), editor swap/backup/lock files.
pub fn is_ignored_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.')
        || name.ends_with('~')
        || name == "4913"
        || name.starts_with("~$")
        || (name.starts_with('#') && name.ends_with('#'))
        || [
            ".swp",
            ".swo",
            ".swx",
            ".swn",
            ".tmp",
            ".part",
            ".crdownload",
            ".kate-swp",
            ".bak",
        ]
        .iter()
        .any(|s| lower.ends_with(s))
        || lower == "thumbs.db"
        || lower == "desktop.ini"
}

/// Whether a vault path may be materialised on disk: canonical, and no
/// hidden segment (a collaborator must not be able to plant `.git/hooks/...`).
/// On Windows, segments must also be valid Win32 file names (no drive
/// prefixes, reserved characters or device names), so a vault path can never
/// escape the mirror or export directory.
pub fn is_safe_vault_path(p: &str) -> bool {
    is_safe_vault_path_for(p, cfg!(windows))
}

/// [`is_safe_vault_path`] with the Windows rules switched on or off (tests).
pub fn is_safe_vault_path_for(p: &str, windows: bool) -> bool {
    // Normalizing may only change how accents are written (macOS names).
    paths::normalize(p).is_ok_and(|n| n == paths::nfc(p))
        && p.split('/').all(|s| {
            !is_ignored_name(s) && !s.contains('\0') && (!windows || is_windows_safe_name(s))
        })
}

/// A valid Win32 file name: none of `\ / : * ? " < > |` or control characters
/// (`:` would also allow drive prefixes such as `C:` and NTFS alternate data
/// streams), no trailing dot or space (Windows silently strips them), and not
/// a reserved device name (`CON`, `NUL`, `COM1`, …, also with an extension).
pub fn is_windows_safe_name(s: &str) -> bool {
    !s.is_empty()
        && !s.chars().any(|c| {
            matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
        })
        && !s.ends_with(['.', ' '])
        && !is_reserved_windows_name(s)
}

fn is_reserved_windows_name(s: &str) -> bool {
    let stem = s
        .split('.')
        .next()
        .unwrap_or(s)
        .trim_end_matches(' ')
        .to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(rest) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut chars = rest.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
    )
}

/// Directory name for a vault: its name with path separators and characters
/// that are invalid on common filesystems replaced.
pub fn sanitize_dir_name(name: &str, fallback: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    s = s
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .to_string();
    if s.is_empty() || s == ".." {
        s = fallback.to_string();
    }
    if is_reserved_windows_name(&s) {
        s = format!("_{s}");
    }
    if s.len() > 200 {
        let mut cut = 200;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

/// Disk path of a `/`-separated relative path below `dir`. Every segment must
/// be one plain path component (no drive prefix, root, `..`, or a separator
/// of the platform), and the result must stay below `dir`. Nor may it lead
/// into another Markdown folder (one holding a `.notekpr-folder`): nothing
/// in one is ever read or written from another.
pub(crate) fn disk_path(dir: &Path, rel: &str) -> Result<PathBuf> {
    use std::path::Component;
    let mut p = dir.to_path_buf();
    for seg in rel.split('/') {
        let mut comps = Path::new(seg).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(c)), None) if c == std::ffi::OsStr::new(seg) => {
                p.push(c);
                if folder_claim::holds_marker(&p) {
                    bail!(NestedFolder(p));
                }
            }
            _ => bail!("a path segment is not supported on this system"),
        }
    }
    if p == dir || !p.starts_with(dir) {
        bail!("a path does not stay inside its directory");
    }
    Ok(p)
}

/// Another Markdown folder inside this one: never reached into.
#[derive(Debug)]
pub(crate) struct NestedFolder(PathBuf);

impl std::fmt::Display for NestedFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} holds a {} (another Markdown folder): nothing in it is synced from here",
            self.0.display(),
            folder_claim::MARKER
        )
    }
}

impl std::error::Error for NestedFolder {}

pub(super) fn conflict_name(path: &str, taken: impl Fn(&str) -> bool) -> String {
    let stamp = ui::fmt_time(notekpr_core::now_ms())
        .replace(':', "")
        .replace('T', " ")
        .replace('Z', "");
    let parent = paths::parent(path);
    let name = paths::file_name(path);
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    paths::unique(
        &paths::join(parent, &format!("{stem} (conflict {stamp}){ext}")),
        taken,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_rules() {
        for n in [
            ".git",
            ".obsidian",
            ".trash",
            ".#note.md",
            "note.md~",
            "note.md.swp",
            ".note.md.swp",
            "4913",
            "#x#",
            "~$doc.docx",
            ".x.cpn-tmp-abc",
        ] {
            assert!(is_ignored_name(n), "{n}");
        }
        for n in ["note.md", "image.png", "Ideas", "4914", "a~b.md"] {
            assert!(!is_ignored_name(n), "{n}");
        }
    }

    #[test]
    fn path_safety_and_dir_names() {
        assert!(is_safe_vault_path("Ideas/First.md"));
        assert!(!is_safe_vault_path(".git/hooks/post-commit"));
        assert!(!is_safe_vault_path("a/.hidden.md"));
        assert!(!is_safe_vault_path("a//b.md"));
        assert!(!is_safe_vault_path("../x.md"));
        assert!(!is_safe_vault_path("/abs.md"));
        assert_eq!(sanitize_dir_name("Family / Home", "id"), "Family _ Home");
        assert_eq!(sanitize_dir_name("..", "id"), "id");
        assert_eq!(sanitize_dir_name("  .hidden ", "id"), "hidden");
        assert_eq!(sanitize_dir_name("a:b*c?", "id"), "a_b_c_");
        assert_eq!(sanitize_dir_name("tab\there", "id"), "tab_here");
        assert_eq!(sanitize_dir_name("", "fallback"), "fallback");
        assert_eq!(sanitize_dir_name("con", "id"), "_con");
        let d = disk_path(Path::new("/m/v"), "a/b.md").unwrap();
        assert_eq!(d, Path::new("/m/v/a/b.md"));
        for bad in ["", "a//b", "..", "a/../b", "/abs", "a/./b"] {
            assert!(disk_path(Path::new("/m/v"), bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn windows_path_rules() {
        // Fine on Unix, rejected for Windows: drive prefixes and streams,
        // reserved characters, device names, trailing dots and spaces.
        for p in [
            "C:/x.md",
            "C:",
            "a/C:evil.md",
            "notes/x.md:stream",
            "a/b?.md",
            "a/<b>.md",
            "a/b|c.md",
            "a/\"q\".md",
            "a/b*.md",
            "CON",
            "con.md",
            "a/NUL.txt",
            "a/com1.md",
            "LPT9.md",
            "a/COM\u{b9}.md",
            "dir./x.md",
            "a/x.md.",
        ] {
            assert!(is_safe_vault_path_for(p, false), "{p}");
            assert!(!is_safe_vault_path_for(p, true), "{p}");
        }
        for p in [
            "Notes/Meeting 10-30.md",
            "a/console.md",
            "a/COM10.md",
            "a/CONFIG.md",
            "ä/ö ü.md",
        ] {
            assert!(is_safe_vault_path_for(p, true), "{p}");
        }
        // Path separators of any platform never survive normalisation.
        assert!(!is_safe_vault_path_for("a\\..\\..\\x.md", false));
        assert!(!is_safe_vault_path_for("a\\b.md", true));
    }

    fn entry(id: &str, path: &str) -> (String, (String, notekpr_core::doc::Entry)) {
        let e = notekpr_core::doc::Entry {
            id: id.into(),
            path: path.into(),
            kind: EntryKind::Note,
            created: 0,
            modified: 0,
            size: None,
            mime: None,
            trashed: None,
            purged: None,
            icon: None,
            picture: None,
            order: None,
        };
        (id.to_string(), (path.to_string(), e))
    }

    #[test]
    fn case_variants_get_distinct_files_where_case_is_ignored() {
        let live: BTreeMap<_, _> = [
            entry("b", "idea.md"),
            entry("a", "Idea.md"),
            entry("c", "idea 2.md"),
            entry("d", "Other.md"),
        ]
        .into_iter()
        .collect();
        let none = BTreeMap::new();
        // Case-sensitive: everything at its own path.
        let plain = assign_disk_paths(&live, &none, Fold::default());
        assert!(plain.iter().all(|(id, d)| *d == live[id].0), "{plain:?}");
        // Case-insensitive: "Idea.md" keeps the name, "idea.md" moves aside
        // without taking the real "idea 2.md".
        let folded = assign_disk_paths(&live, &none, CASE);
        assert_eq!(folded["a"], "Idea.md");
        assert_eq!(folded["c"], "idea 2.md");
        assert_eq!(folded["b"], "idea 3.md");
        assert_eq!(folded["d"], "Other.md");
        let keys: BTreeSet<String> = folded.values().map(|d| d.to_lowercase()).collect();
        assert_eq!(keys.len(), 4);
        // A file already on disk stays where it is.
        let mut files = BTreeMap::new();
        files.insert(
            "b".to_string(),
            FileRecord {
                path: "idea.md".into(),
                disk: None,
                kind: EntryKind::Note,
                hash: String::new(),
                size: 0,
                mtime_ns: 0,
                checked_ns: 0,
                bases: vec![],
            },
        );
        let kept = assign_disk_paths(&live, &files, CASE);
        assert_eq!(kept["b"], "idea.md");
        assert_eq!(kept["a"], "Idea 3.md");
    }

    /// A case-insensitive file system (Windows; macOS ignores accents too).
    const CASE: Fold = Fold {
        case: true,
        unicode: false,
    };

    #[test]
    fn names_compare_as_the_file_system_does() {
        let (decomposed, composed) = ("Notes/Cafe\u{301}.md", "Notes/Caf\u{e9}.md");
        let mac = Fold {
            case: true,
            unicode: true,
        };
        assert_eq!(
            fold_key(mac, decomposed),
            fold_key(mac, "notes/caf\u{e9}.md")
        );
        // Elsewhere both are real, different names.
        assert_ne!(
            fold_key(Fold::default(), decomposed),
            fold_key(Fold::default(), composed)
        );
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("x\u{e9}"), "").unwrap();
        let expected = d.path().join("xe\u{301}").exists();
        assert_eq!(is_unicode_insensitive(d.path()).unwrap(), expected);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn case_probe_matches_the_file_system() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("probe"), "").unwrap();
        let expected = d.path().join("PROBE").exists();
        assert_eq!(is_case_insensitive(d.path()).unwrap(), expected);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn conflict_names_are_unique() {
        let n = conflict_name("Ideas/Note.md", |_| false);
        assert!(n.starts_with("Ideas/Note (conflict "));
        assert!(n.ends_with(").md"));
    }
}

/// Property tests for the path rules that keep mirrored files inside their
/// folder and apart from each other [C-H6, C-H7].
#[cfg(test)]
mod path_properties {
    use super::*;
    use notekpr_core::doc::Entry;
    use proptest::prelude::*;

    const ALPHABET: &[char] = &[
        'a', 'B', 'n', 'N', '1', ' ', '.', '.', '/', '/', '\\', ':', '*', '?', '"', '<', '>', '|',
        '-', '_', '~', '\0', '\t', 'é', 'É', 'ß', 'İ', '€', '😀', '\u{202e}',
    ];
    const WORDS: &[&str] = &[
        "con", "CON", "nul.md", "Com1", "lpt9.txt", "..", ".", "a", "A", "Notes", "notes",
    ];

    fn text(max: usize) -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop_oneof![
                4 => prop::sample::select(ALPHABET).prop_map(|c| c.to_string()),
                1 => prop::sample::select(WORDS).prop_map(str::to_string),
            ],
            0..max,
        )
        .prop_map(|v| v.concat())
    }

    fn cases() -> u32 {
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(512)
    }

    fn entry(id: &str, path: &str) -> (String, (String, Entry)) {
        let e = Entry {
            id: id.into(),
            path: path.into(),
            kind: EntryKind::Note,
            created: 0,
            modified: 0,
            trashed: None,
            purged: None,
            size: None,
            mime: None,
            icon: None,
            picture: None,
            order: None,
        };
        (id.to_string(), (path.to_string(), e))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(cases()))]

        /// A path accepted for mirroring maps below the mirror folder, one
        /// plain component per segment, also under Windows' rules.
        #[test]
        fn safe_paths_stay_inside(p in text(40)) {
            let base = Path::new("/mirror/Vault");
            for windows in [false, true] {
                if !is_safe_vault_path_for(&p, windows) {
                    continue;
                }
                let d = disk_path(base, &p).unwrap();
                prop_assert!(d.starts_with(base) && d != base);
                prop_assert_eq!(
                    d.strip_prefix(base).unwrap().components().count(),
                    p.split('/').count()
                );
                prop_assert!(p.split('/').all(|s| s != ".." && s != "." && !s.is_empty()));
                if windows {
                    prop_assert!(p.split('/').all(is_windows_safe_name));
                }
            }
        }

        /// Whatever disk_path accepts stays below its directory.
        #[test]
        fn disk_paths_never_escape(p in text(40)) {
            let base = Path::new("/mirror/Vault");
            if let Ok(d) = disk_path(base, &p) {
                prop_assert!(d.starts_with(base) && d != base);
                prop_assert!(!d.components().any(|c| matches!(c, std::path::Component::ParentDir)));
            }
        }

        /// Vault folder names are always usable on every common file system.
        #[test]
        fn vault_folder_names_are_safe(name in text(60)) {
            let n = sanitize_dir_name(&name, "Vault");
            prop_assert!(is_windows_safe_name(&n), "{n:?}");
            prop_assert!(!n.starts_with('.') && n.len() <= 200 && !n.contains('/'));
        }

        /// On a case-insensitive file system every note still gets its own
        /// file; paths that don't clash keep their name. On a case-sensitive
        /// one nothing is renamed.
        #[test]
        fn case_clashes_get_distinct_files(paths in prop::collection::btree_set(
            prop::collection::vec(prop::sample::select(&["a", "A", "b", "Ä", "ä", "ß", "SS"][..]), 1..4)
                .prop_map(|v| v.concat() + ".md"),
            1..8,
        )) {
            let live: BTreeMap<_, _> = paths
                .iter()
                .enumerate()
                .map(|(i, p)| entry(&format!("n{i}"), p))
                .collect();
            let plain = assign_disk_paths(&live, &BTreeMap::new(), Fold::default());
            prop_assert!(live.iter().all(|(id, (p, _))| plain[id] == *p));

            let case = Fold { case: true, unicode: false };
            let folded = assign_disk_paths(&live, &BTreeMap::new(), case);
            prop_assert_eq!(folded.len(), live.len());
            let keys: BTreeSet<String> = folded.values().map(|d| fold_key(case, d)).collect();
            prop_assert_eq!(keys.len(), folded.len(), "two notes share a file: {:?}", folded);
            for (id, (p, _)) in &live {
                let clashes = live.values().filter(|(q, _)| fold_key(case, q) == fold_key(case, p)).count();
                if clashes == 1 {
                    prop_assert_eq!(&folded[id], p);
                }
            }
        }
    }
}
