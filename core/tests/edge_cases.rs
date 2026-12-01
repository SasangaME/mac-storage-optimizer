//! Edge cases of the scanner on temporary folders (M1, NFR-7): sparse files, APFS clones,
//! hard links, symbolic links, paths that cannot be read, and files that change during a
//! scan (NFR-8). The basic cases are in `scanner.rs`.

mod common;

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use common::{Locked, MIB, clone_file, is_root, run, size_of, temp, write_file};
use mso_core::index::{EntryKind, Index};
use mso_core::scanner::{CancelToken, ScanOptions, scan};

/// The kind of the entry at `path`.
fn kind_of(index: &Index, path: &Path) -> EntryKind {
    let (id, _) = index
        .iter()
        .find(|(id, _)| index.path(*id).as_deref() == Some(path))
        .unwrap_or_else(|| panic!("{path:?} is not in the index"));
    index.get(id).unwrap().kind()
}

// ---------------------------------------------------------------------------------------
// Sparse files (FR-3)

#[test]
fn sparse_file_counts_only_the_written_part() {
    let (_guard, root) = temp();
    let path = root.join("sparse");
    let mut f = File::create(&path).unwrap();
    f.set_len(1024 * MIB).unwrap();
    f.seek(SeekFrom::Start(512 * MIB)).unwrap();
    f.write_all(&vec![0xCDu8; MIB as usize]).unwrap();
    f.sync_all().unwrap();
    drop(f);
    assert_eq!(fs::metadata(&path).unwrap().len(), 1024 * MIB);

    let result = run(&root);
    let size = size_of(&result.index, &path);
    assert!((MIB..2 * MIB).contains(&size), "{size}");
    assert!(result.index.total_size() < 3 * MIB);
}

#[test]
fn empty_file_uses_no_blocks() {
    let (_guard, root) = temp();
    File::create(root.join("empty")).unwrap();
    let result = run(&root);
    assert_eq!(size_of(&result.index, &root.join("empty")), 0);
}

// ---------------------------------------------------------------------------------------
// APFS clones (FR-3, FR-4)

#[test]
fn clones_in_different_folders_count_once() {
    let (_guard, root) = temp();
    for d in ["a", "b", "c"] {
        fs::create_dir(root.join(d)).unwrap();
    }
    write_file(&root.join("a/orig"), 8 * MIB);
    if !clone_file(&root.join("a/orig"), &root.join("b/clone"))
        || !clone_file(&root.join("b/clone"), &root.join("c/clone_of_clone"))
    {
        eprintln!("skipped: the temporary folder does not support clones");
        return;
    }

    let result = run(&root);
    let index = &result.index;
    let sizes: Vec<u64> = ["a", "b", "c"]
        .iter()
        .map(|d| size_of(index, &root.join(d)))
        .collect();
    let sum: u64 = sizes.iter().sum();
    assert!((8 * MIB..9 * MIB).contains(&sum), "{sizes:?}");
    // One folder gets the shared data. The other two get almost nothing.
    assert_eq!(
        sizes.iter().filter(|&&s| s >= 8 * MIB).count(),
        1,
        "{sizes:?}"
    );
    assert!(index.total_size() < 9 * MIB);
}

#[test]
fn changed_clone_is_never_counted_below_its_real_use() {
    let (_guard, root) = temp();
    write_file(&root.join("orig"), 8 * MIB);
    if !clone_file(&root.join("orig"), &root.join("clone")) {
        eprintln!("skipped: the temporary folder does not support clones");
        return;
    }
    // Change the first 1 MiB of the clone. The disk now holds about 9 MiB.
    let mut f = OpenOptions::new()
        .write(true)
        .open(root.join("clone"))
        .unwrap();
    f.write_all(&vec![0x11u8; MIB as usize]).unwrap();
    f.sync_all().unwrap();
    drop(f);

    let result = run(&root);
    let total = result.index.total_size();
    // A changed clone gets a new clone ID, so the scanner can count the shared data two
    // times (see the `scanner` module docs). It must never count less than the real use,
    // and never more than the two full files.
    assert!(total >= 9 * MIB, "{total}");
    assert!(total <= 16 * MIB + MIB, "{total}");
}

// ---------------------------------------------------------------------------------------
// Hard links (FR-4)

#[test]
fn hard_links_in_different_folders_count_once() {
    let (_guard, root) = temp();
    for d in ["a", "b", "c"] {
        fs::create_dir(root.join(d)).unwrap();
    }
    write_file(&root.join("a/f"), 4 * MIB);
    fs::hard_link(root.join("a/f"), root.join("b/f")).unwrap();
    fs::hard_link(root.join("a/f"), root.join("c/f")).unwrap();

    let result = run(&root);
    let index = &result.index;
    let sizes: Vec<u64> = ["a/f", "b/f", "c/f"]
        .iter()
        .map(|p| size_of(index, &root.join(p)))
        .collect();
    assert_eq!(sizes.iter().filter(|&&s| s > 0).count(), 1, "{sizes:?}");
    assert!(sizes.iter().sum::<u64>() >= 4 * MIB, "{sizes:?}");
    assert!(index.total_size() < 5 * MIB);
}

#[test]
fn hard_link_with_its_other_name_outside_the_root_is_counted() {
    let (_guard, parent) = temp();
    let root = parent.join("root");
    fs::create_dir(&root).unwrap();
    write_file(&parent.join("outside"), 4 * MIB);
    fs::hard_link(parent.join("outside"), root.join("inside")).unwrap();

    let result = run(&root);
    assert!(size_of(&result.index, &root.join("inside")) >= 4 * MIB);
}

#[test]
fn hard_link_totals_do_not_depend_on_the_thread_count() {
    let (_guard, root) = temp();
    write_file(&root.join("f"), MIB);
    for i in 0..20 {
        let d = root.join(format!("d{i}"));
        fs::create_dir(&d).unwrap();
        fs::hard_link(root.join("f"), d.join("f")).unwrap();
    }
    for threads in [1, 2, 8] {
        let options = ScanOptions {
            threads,
            ..ScanOptions::default()
        };
        let result = scan(&root, &options, &CancelToken::new(), None).unwrap();
        let total = result.index.total_size();
        assert!(
            (MIB..2 * MIB).contains(&total),
            "{threads} threads: {total}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// Symbolic links (FR-5)

#[test]
fn dangling_symlink_is_an_entry_not_an_issue() {
    let (_guard, root) = temp();
    symlink(root.join("does-not-exist"), root.join("dangling")).unwrap();

    let result = run(&root);
    assert!(result.issues.is_empty(), "{:?}", result.issues);
    assert_eq!(
        kind_of(&result.index, &root.join("dangling")),
        EntryKind::Symlink
    );
}

#[test]
fn symlink_cycle_does_not_hang() {
    let (_guard, root) = temp();
    symlink(root.join("b"), root.join("a")).unwrap();
    symlink(root.join("a"), root.join("b")).unwrap();

    let result = run(&root);
    assert!(result.issues.is_empty(), "{:?}", result.issues);
    assert_eq!(result.index.entry_count(), 3);
}

#[test]
fn symlink_to_a_file_in_the_scan_does_not_count_the_file_again() {
    let (_guard, root) = temp();
    write_file(&root.join("f"), 4 * MIB);
    symlink(root.join("f"), root.join("link")).unwrap();

    let result = run(&root);
    let index = &result.index;
    assert!(size_of(index, &root.join("link")) < MIB);
    assert!(index.total_size() < 5 * MIB);
    assert!(index.largest_files(10).len() == 1);
}

#[test]
fn symlinked_root_is_resolved() {
    let (_guard, parent) = temp();
    let real = parent.join("real");
    fs::create_dir(&real).unwrap();
    write_file(&real.join("f"), MIB);
    symlink(&real, parent.join("alias")).unwrap();

    let result = run(&parent.join("alias"));
    let index = &result.index;
    assert_eq!(index.path(index.root()).unwrap(), real);
    assert!(size_of(index, &real.join("f")) >= MIB);
}

// ---------------------------------------------------------------------------------------
// Paths that cannot be read (FR-8)

#[test]
fn each_unreadable_folder_is_recorded_and_the_rest_is_scanned() {
    if is_root() {
        eprintln!("skipped: root can read every folder");
        return;
    }
    let (_guard, root) = temp();
    let shallow = root.join("shallow");
    let deep = root.join("x/y/z/deep");
    fs::create_dir(&shallow).unwrap();
    fs::create_dir_all(&deep).unwrap();
    write_file(&shallow.join("f"), MIB);
    write_file(&deep.join("f"), MIB);
    write_file(&root.join("x/y/ok"), MIB);

    let result = {
        let _a = Locked::new(&shallow, 0o000);
        let _b = Locked::new(&deep, 0o000);
        run(&root)
    };

    let mut paths: Vec<_> = result.issues.iter().map(|i| i.path.clone()).collect();
    paths.sort();
    assert_eq!(paths, [shallow.clone(), deep.clone()]);
    assert!(
        result
            .issues
            .iter()
            .all(|i| i.error.kind() == std::io::ErrorKind::PermissionDenied)
    );
    // The locked folders are in the index, but empty. The rest is complete.
    assert_eq!(kind_of(&result.index, &shallow), EntryKind::Dir);
    assert_eq!(kind_of(&result.index, &deep), EntryKind::Dir);
    assert!(size_of(&result.index, &root.join("x/y/ok")) >= MIB);
    assert!(!result.cancelled);
}

#[test]
fn folder_that_can_be_listed_but_not_entered_records_each_child() {
    if is_root() {
        eprintln!("skipped: root can read every folder");
        return;
    }
    let (_guard, root) = temp();
    let dir = root.join("no-search");
    fs::create_dir(&dir).unwrap();
    write_file(&dir.join("a"), MIB);
    write_file(&dir.join("b"), MIB);

    // Read but no execute: the names can be listed, but their metadata cannot be read.
    let result = {
        let _lock = Locked::new(&dir, 0o644);
        run(&root)
    };

    let mut paths: Vec<_> = result.issues.iter().map(|i| i.path.clone()).collect();
    paths.sort();
    assert_eq!(paths, [dir.join("a"), dir.join("b")]);
    assert!(size_of(&result.index, &dir) < MIB);
}

#[test]
fn unreadable_file_is_still_measured() {
    if is_root() {
        eprintln!("skipped: root can read every file");
        return;
    }
    let (_guard, root) = temp();
    let file = root.join("locked");
    write_file(&file, MIB);

    // The scanner reads only the metadata of a file, never its contents.
    let result = {
        let _lock = Locked::new(&file, 0o000);
        run(&root)
    };
    assert!(result.issues.is_empty(), "{:?}", result.issues);
    assert!(size_of(&result.index, &file) >= MIB);
}

#[test]
fn unreadable_root_gives_one_issue() {
    if is_root() {
        eprintln!("skipped: root can read every folder");
        return;
    }
    let (_guard, parent) = temp();
    let root = parent.join("locked");
    fs::create_dir(&root).unwrap();
    write_file(&root.join("f"), MIB);

    let result = {
        let _lock = Locked::new(&root, 0o000);
        run(&root)
    };
    assert_eq!(result.issues.len(), 1, "{:?}", result.issues);
    assert_eq!(result.issues[0].path, root);
    assert_eq!(result.index.entry_count(), 1);
    assert!(!result.cancelled);
}

// ---------------------------------------------------------------------------------------
// Files that change during a scan (NFR-8)

#[test]
fn files_that_appear_and_disappear_during_the_scan_do_not_stop_it() {
    let (_guard, root) = temp();
    for i in 0..50 {
        let d = root.join(format!("stable{i}"));
        fs::create_dir(&d).unwrap();
        for j in 0..20 {
            File::create(d.join(format!("f{j}"))).unwrap();
        }
    }

    // A second thread makes and removes whole folders while the scans run.
    let done = Arc::new(AtomicBool::new(false));
    let churn = {
        let (done, root) = (done.clone(), root.clone());
        thread::spawn(move || {
            let mut round = 0u64;
            while !done.load(Ordering::Relaxed) {
                let d = root.join(format!("churn{}", round % 8));
                if fs::create_dir_all(d.join("sub")).is_ok() {
                    for j in 0..20 {
                        let _ = fs::write(d.join(format!("sub/f{j}")), b"data");
                    }
                }
                let _ = fs::remove_dir_all(root.join(format!("churn{}", (round + 4) % 8)));
                round += 1;
            }
        })
    };

    for _ in 0..30 {
        let result = run(&root);
        assert!(!result.cancelled);
        // Every stable entry is found, whatever the churn did.
        assert!(
            result.index.entry_count() > 50 * 21,
            "{}",
            result.index.entry_count()
        );
        for issue in &result.issues {
            assert!(issue.path.starts_with(&root), "{:?}", issue.path);
            assert!(
                issue.path.to_string_lossy().contains("churn"),
                "{:?}",
                issue.path
            );
        }
    }
    done.store(true, Ordering::Relaxed);
    churn.join().unwrap();
}
