//! Tests for `core::protected` (FR-33). The tests only read the disk: they make files in a
//! temporary folder and check paths. Nothing is removed.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use mso_core::protected::{ProtectedPaths, Refusal, Scope};

/// A fake home folder with the usual folders, and the rules for it.
struct Home {
    _dir: tempfile::TempDir,
    /// The home folder, with the symbolic links resolved (`/var` → `/private/var`).
    home: PathBuf,
    paths: ProtectedPaths,
}

fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(dir.path()).unwrap().join("home");
    for d in [
        ".Trash",
        ".ssh",
        "Documents",
        "Desktop",
        "Downloads",
        "Pictures/Photos Library.photoslibrary/database",
        "Library/Caches/com.example.app",
        "Library/Keychains",
        "Library/Mobile Documents/com~apple~CloudDocs",
        "Library/Logs/Example",
    ] {
        fs::create_dir_all(home.join(d)).unwrap();
    }
    fs::write(home.join("Documents/report.pdf"), b"x").unwrap();
    fs::write(home.join("Library/Keychains/login.keychain-db"), b"x").unwrap();
    let paths = ProtectedPaths::for_home(&home);
    Home {
        _dir: dir,
        home,
        paths,
    }
}

fn refused(paths: &ProtectedPaths, p: &Path) -> Refusal {
    match paths.check(p) {
        Err(r) => r,
        Ok(resolved) => panic!("{p:?} was accepted as {resolved:?}"),
    }
}

fn accepted(paths: &ProtectedPaths, p: &Path) -> PathBuf {
    paths
        .check(p)
        .unwrap_or_else(|r| panic!("{p:?} was refused: {r}"))
}

#[test]
fn exact_rules_protect_the_folder_but_not_its_contents() {
    let h = home();
    for rel in [
        "",
        "Documents",
        "Downloads",
        "Library",
        "Library/Caches",
        ".Trash",
    ] {
        let p = if rel.is_empty() {
            h.home.clone()
        } else {
            h.home.join(rel)
        };
        assert!(
            matches!(
                refused(&h.paths, &p),
                Refusal::IsProtected { .. } | Refusal::ContainsProtected { .. }
            ),
            "{rel}"
        );
    }
    accepted(&h.paths, &h.home.join("Documents/report.pdf"));
    accepted(&h.paths, &h.home.join("Library/Caches/com.example.app"));
    accepted(&h.paths, &h.home.join("Library/Logs/Example"));
}

#[test]
fn tree_rules_protect_everything_below() {
    let h = home();
    for rel in [
        "Library/Keychains",
        "Library/Keychains/login.keychain-db",
        "Library/Mobile Documents/com~apple~CloudDocs",
        "Pictures/Photos Library.photoslibrary/database",
        ".ssh/id_ed25519", // does not exist: still refused
    ] {
        let r = refused(&h.paths, &h.home.join(rel));
        assert!(
            matches!(
                r,
                Refusal::IsProtected { .. } | Refusal::InsideProtected { .. }
            ),
            "{rel}: {r}"
        );
    }
}

#[test]
fn a_parent_of_a_protected_path_is_refused() {
    let h = home();
    // `Pictures` is exact, but it also contains the Photos library.
    assert!(matches!(
        refused(&h.paths, &h.home.join("Pictures")),
        Refusal::IsProtected { .. }
    ));
    // The parent of the fake home contains the home.
    let r = refused(&h.paths, h.home.parent().unwrap());
    assert!(matches!(r, Refusal::ContainsProtected { .. }), "{r}");
}

#[test]
fn trailing_slash_and_dot_do_not_change_the_result() {
    let h = home();
    let docs = format!("{}/Documents/", h.home.display());
    refused(&h.paths, Path::new(&docs));
    let docs = format!("{}/./Documents/.", h.home.display());
    refused(&h.paths, Path::new(&docs));
}

#[test]
fn other_case_is_the_same_path() {
    let h = home();
    refused(&h.paths, &h.home.join("DOCUMENTS"));
    refused(
        &h.paths,
        &h.home.join("library/KEYCHAINS/login.keychain-db"),
    );
}

#[test]
fn unicode_form_does_not_matter() {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let nfd_home = base.join("Jose\u{301}");
    fs::create_dir_all(nfd_home.join("Documents")).unwrap();
    let paths = ProtectedPaths::for_home(&nfd_home);
    // The same names in NFC.
    refused(&paths, &base.join("Jos\u{e9}"));
    refused(&paths, &base.join("Jos\u{e9}/Documents"));
}

#[test]
fn parent_components_are_refused() {
    let h = home();
    let p = h.home.join("Documents/../Documents");
    assert_eq!(refused(&h.paths, &p), Refusal::ParentComponent);
    let p = h.home.join("Downloads/../Library/Keychains");
    assert_eq!(refused(&h.paths, &p), Refusal::ParentComponent);
}

#[test]
fn relative_paths_are_refused() {
    let h = home();
    assert_eq!(
        refused(&h.paths, Path::new("Documents")),
        Refusal::NotAbsolute
    );
    assert_eq!(refused(&h.paths, Path::new("")), Refusal::NotAbsolute);
}

#[test]
fn a_symbolic_link_in_the_parent_is_resolved() {
    let h = home();
    let link = h.home.parent().unwrap().join("link-to-home");
    symlink(&h.home, &link).unwrap();
    refused(&h.paths, &link.join("Documents"));
    refused(&h.paths, &link.join("Library/Keychains/login.keychain-db"));
    let ok = accepted(&h.paths, &link.join("Documents/report.pdf"));
    assert_eq!(ok, h.home.join("Documents/report.pdf"));
}

#[test]
fn a_symbolic_link_to_a_protected_path_is_the_link() {
    let h = home();
    let link = h.home.join("Downloads/keys");
    symlink(h.home.join("Library/Keychains"), &link).unwrap();
    // The cleaner removes the link itself, so the link is accepted, as the link.
    assert_eq!(accepted(&h.paths, &link), link);
    // But nothing through the link.
    refused(&h.paths, &link.join("login.keychain-db"));
}

#[test]
fn a_symbolic_link_rule_protects_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let real_docs = base.join("elsewhere/Docs");
    let home = base.join("home");
    fs::create_dir_all(&real_docs).unwrap();
    fs::create_dir_all(&home).unwrap();
    symlink(&real_docs, home.join("Documents")).unwrap();
    let paths = ProtectedPaths::for_home(&home);
    refused(&paths, &home.join("Documents"));
    refused(&paths, &real_docs);
}

#[test]
fn system_paths_are_refused() {
    let h = home();
    for p in [
        "/",
        "/System",
        "/System/Library/CoreServices/Finder.app",
        "/System/Volumes/Data/Users",
        "/Library/Preferences",
        "/usr/bin/ls",
        "/bin",
        "/etc",
        "/etc/hosts",
        "/private/etc/hosts",
        "/tmp",
        "/var",
        "/private",
        "/private/var",
        "/private/var/db/something",
        "/Applications",
        "/Users",
        "/Users/Shared",
        "/Volumes",
        "/opt/homebrew/bin/brew",
    ] {
        refused(&h.paths, Path::new(p));
    }
}

#[test]
fn ordinary_paths_outside_the_rules_are_accepted() {
    let h = home();
    accepted(&h.paths, Path::new("/Applications/Example.app"));
    accepted(&h.paths, Path::new("/private/tmp/some-file"));
    // `/tmp` resolves to `/private/tmp`.
    assert_eq!(
        accepted(&h.paths, Path::new("/tmp/some-file")),
        PathBuf::from("/private/tmp/some-file")
    );
}

#[test]
fn a_mount_point_is_refused() {
    let h = home();
    // `/dev` is devfs, a different volume from `/`. It is not in the rules.
    assert_eq!(refused(&h.paths, Path::new("/dev")), Refusal::MountPoint);
}

#[test]
fn added_folders_are_tree_rules() {
    let mut h = home();
    let work = h.home.join("Work");
    fs::create_dir_all(work.join("project")).unwrap();
    accepted(&h.paths, &work.join("project"));
    assert!(h.paths.add(&work));
    refused(&h.paths, &work.join("project"));
    refused(&h.paths, &work.join("project/new-file"));
    assert!(!h.paths.add(Path::new("relative")));
    assert!(
        h.paths
            .rules()
            .any(|(p, s)| p == work.to_str().unwrap() && s == Scope::Tree)
    );
}
