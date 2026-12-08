//! Integration tests for the duplicate finder (M2, FR-12).

mod common;

use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, UNIX_EPOCH};

use common::{Locked, clone_file, is_root, run, temp};
use mso_core::classifier::{Category, ClassifyOptions, Reason, duplicate_items};
use mso_core::duplicates::{DuplicateOptions, Duplicates, Stage, find_duplicates};
use mso_core::index::Index;
use mso_core::scanner::CancelToken;

const KIB: usize = 1024;

/// `len` bytes of a pattern that depends on `seed`, so that files of the same length can be
/// different.
fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn set_mtime(path: &Path, secs: u64) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(secs)))
        .unwrap();
}

fn options() -> DuplicateOptions {
    DuplicateOptions {
        min_size: 1,
        skip: Vec::new(),
        threads: 2,
        progress_interval: Duration::from_millis(1),
    }
}

fn find(root: &Path, options: &DuplicateOptions) -> (Index, Duplicates) {
    let scan = run(root);
    let dups = find_duplicates(&scan.index, options, &CancelToken::new(), None);
    (scan.index, dups)
}

/// The groups as sorted lists of paths relative to `root`. The kept file stays first.
fn paths(index: &Index, dups: &Duplicates, root: &Path) -> Vec<Vec<String>> {
    dups.groups
        .iter()
        .map(|g| {
            g.files
                .iter()
                .map(|&id| {
                    let p = index.path(id).unwrap();
                    p.strip_prefix(root).unwrap().to_string_lossy().into_owned()
                })
                .collect()
        })
        .collect()
}

#[test]
fn copies_are_found_and_the_oldest_is_kept() {
    let (_guard, root) = temp();
    let data = pattern(3 * 1024 * KIB + 7, 1); // more than one block of the full hash
    write(&root.join("a/photo.jpg"), &data);
    write(&root.join("b/photo copy.jpg"), &data);
    write(&root.join("c/photo (2).jpg"), &data);
    write(&root.join("other.jpg"), &pattern(data.len(), 2));
    set_mtime(&root.join("a/photo.jpg"), 1_700_000_300);
    set_mtime(&root.join("b/photo copy.jpg"), 1_700_000_100);
    set_mtime(&root.join("c/photo (2).jpg"), 1_700_000_200);

    let (index, dups) = find(&root, &options());
    assert!(dups.issues.is_empty(), "{:?}", dups.issues);
    assert!(!dups.cancelled);
    assert_eq!(
        paths(&index, &dups, &root),
        [["b/photo copy.jpg", "c/photo (2).jpg", "a/photo.jpg"]]
    );
    let g = &dups.groups[0];
    assert_eq!(g.len, data.len() as u64);
    assert!(g.reclaimable >= 2 * data.len() as u64);

    // The classifier lists every copy except the kept one.
    let items = duplicate_items(&dups.groups, &ClassifyOptions::default());
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|i| i.category == Category::Duplicate
        && i.reason
            == Reason::SameContentsAs {
                group: 0,
                copies: 3
            }
        && i.id != g.files[0]));
    let none = ClassifyOptions {
        categories: [Category::Large].into_iter().collect(),
        ..ClassifyOptions::default()
    };
    assert!(duplicate_items(&dups.groups, &none).is_empty());
}

#[test]
fn groups_are_sorted_by_space_to_free() {
    let (_guard, root) = temp();
    for (name, len, seed) in [("small", 100 * KIB, 1), ("big", 900 * KIB, 2)] {
        let data = pattern(len, seed);
        write(&root.join(format!("{name}-1")), &data);
        write(&root.join(format!("{name}-2")), &data);
    }
    let (index, dups) = find(&root, &options());
    let groups = paths(&index, &dups, &root);
    assert_eq!(groups.len(), 2);
    assert!(groups[0][0].starts_with("big"), "{groups:?}");
    assert!(dups.groups[0].reclaimable > dups.groups[1].reclaimable);
}

#[test]
fn same_length_different_contents_are_not_duplicates() {
    let (_guard, root) = temp();
    let base = pattern(200 * KIB, 1);
    let mut start = base.clone();
    start[0] ^= 0xFF;
    let mut end = base.clone();
    *end.last_mut().unwrap() ^= 0xFF;
    // The partial hash reads the first and last 16 KiB: only the full hash sees this one.
    let mut middle = base.clone();
    middle[100 * KIB] ^= 0xFF;
    write(&root.join("base"), &base);
    write(&root.join("start"), &start);
    write(&root.join("end"), &end);
    write(&root.join("middle"), &middle);

    let (_, dups) = find(&root, &options());
    assert!(dups.groups.is_empty(), "{:?}", dups.groups);
    assert!(dups.issues.is_empty(), "{:?}", dups.issues);
}

#[test]
fn small_files_are_compared_too() {
    let (_guard, root) = temp();
    write(&root.join("x"), &pattern(10 * KIB, 3));
    write(&root.join("y"), &pattern(10 * KIB, 3));
    write(&root.join("z"), &pattern(10 * KIB, 4));
    let (index, dups) = find(&root, &options());
    assert_eq!(paths(&index, &dups, &root), [["x", "y"]]);
}

#[test]
fn hard_links_are_not_duplicates() {
    let (_guard, root) = temp();
    write(&root.join("orig"), &pattern(100 * KIB, 1));
    fs::hard_link(root.join("orig"), root.join("link")).unwrap();
    let (_, dups) = find(&root, &options());
    assert!(dups.groups.is_empty(), "{:?}", dups.groups);
}

#[test]
fn apfs_clones_are_not_duplicates() {
    let (_guard, root) = temp();
    write(&root.join("orig"), &pattern(1024 * KIB, 1));
    if !clone_file(&root.join("orig"), &root.join("clone")) {
        eprintln!("skipped: the volume cannot make clones");
        return;
    }
    let (_, dups) = find(&root, &options());
    assert!(dups.groups.is_empty(), "{:?}", dups.groups);
}

#[test]
fn empty_files_are_ignored() {
    let (_guard, root) = temp();
    write(&root.join("e1"), b"");
    write(&root.join("e2"), b"");
    let o = DuplicateOptions {
        min_size: 0,
        ..options()
    };
    let (_, dups) = find(&root, &o);
    assert!(dups.groups.is_empty(), "{:?}", dups.groups);
}

#[test]
fn min_size_limits_the_candidates() {
    let (_guard, root) = temp();
    write(&root.join("a"), &pattern(10 * KIB, 1));
    write(&root.join("b"), &pattern(10 * KIB, 1));
    let o = DuplicateOptions {
        min_size: 1_000_000,
        ..options()
    };
    let (_, dups) = find(&root, &o);
    assert!(dups.groups.is_empty());
}

#[test]
fn unreadable_copy_is_an_issue() {
    if is_root() {
        eprintln!("skipped: root can read every file");
        return;
    }
    let (_guard, root) = temp();
    let data = pattern(100 * KIB, 1);
    for name in ["a", "b", "locked"] {
        write(&root.join(name), &data);
    }
    let _lock = Locked::new(&root.join("locked"), 0o000);

    let (index, dups) = find(&root, &options());
    assert_eq!(paths(&index, &dups, &root), [["a", "b"]]);
    assert_eq!(dups.issues.len(), 1);
    assert_eq!(dups.issues[0].path, root.join("locked"));
}

#[test]
fn file_changed_after_the_scan_is_an_issue() {
    let (_guard, root) = temp();
    let data = pattern(100 * KIB, 1);
    write(&root.join("a"), &data);
    write(&root.join("b"), &data);
    let scan = run(&root);
    set_mtime(&root.join("b"), 1_000_000_000);

    let dups = find_duplicates(&scan.index, &options(), &CancelToken::new(), None);
    assert!(dups.groups.is_empty(), "{:?}", dups.groups);
    let issue_paths: Vec<PathBuf> = dups.issues.iter().map(|i| i.path.clone()).collect();
    assert_eq!(issue_paths, [root.join("b")]);
}

#[test]
fn skipped_folders_are_not_examined() {
    let (_guard, root) = temp();
    let data = pattern(100 * KIB, 1);
    for rel in [
        "keep/a",
        ".git/objects/a",
        ".hidden-copy",
        "web/node_modules/pkg/a",
        "Apps/Tool.app/Contents/a",
        "Pictures/Photos Library.photoslibrary/originals/a",
        "Trash-like/a",
    ] {
        write(&root.join(rel), &data);
    }
    let o = DuplicateOptions {
        skip: vec![root.join("Trash-like")],
        ..options()
    };
    let (_, dups) = find(&root, &o);
    assert!(dups.groups.is_empty(), "{:?}", dups.groups);

    // A second visible copy makes a group.
    write(&root.join("keep/b"), &data);
    let (index, dups) = find(&root, &o);
    assert_eq!(paths(&index, &dups, &root), [["keep/a", "keep/b"]]);
}

#[test]
fn cancel_stops_the_finder() {
    let (_guard, root) = temp();
    let data = pattern(100 * KIB, 1);
    write(&root.join("a"), &data);
    write(&root.join("b"), &data);
    let scan = run(&root);
    let cancel = CancelToken::new();
    cancel.cancel();
    let dups = find_duplicates(&scan.index, &options(), &cancel, None);
    assert!(dups.cancelled);
    assert!(dups.groups.is_empty());
}

#[test]
fn progress_ends_each_stage_complete() {
    let (_guard, root) = temp();
    let data = pattern(100 * KIB, 1);
    write(&root.join("a"), &data);
    write(&root.join("b"), &data);
    let scan = run(&root);
    let (tx, rx) = mpsc::channel();
    let dups = find_duplicates(&scan.index, &options(), &CancelToken::new(), Some(&tx));
    drop(tx);
    assert_eq!(dups.groups.len(), 1);

    let events: Vec<_> = rx.iter().collect();
    for stage in [Stage::Length, Stage::Partial, Stage::Full] {
        let last = events
            .iter()
            .rfind(|e| e.stage == stage)
            .unwrap_or_else(|| panic!("no event for {stage:?}"));
        assert_eq!(last.files_done, last.files_total, "{last:?}");
        assert_eq!(last.bytes_done, last.bytes_total, "{last:?}");
        assert_eq!(last.files_total, 2);
    }
    let full = events.iter().rfind(|e| e.stage == Stage::Full).unwrap();
    assert_eq!(full.bytes_total, 2 * data.len() as u64);
}
