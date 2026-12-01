//! Integration tests for the scanner on temporary folders (M1).

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use mso_core::index::{EntryKind, Index};
use mso_core::scanner::{CancelToken, ScanOptions, scan};

const MIB: u64 = 1024 * 1024;

fn run(root: &Path) -> mso_core::scanner::Scan {
    scan(root, &ScanOptions::default(), &CancelToken::new(), None).unwrap()
}

/// The size the index gives for `path`.
fn size_of(index: &Index, path: &Path) -> u64 {
    let (id, _) = index
        .iter()
        .find(|(id, _)| index.path(*id).as_deref() == Some(path))
        .unwrap_or_else(|| panic!("{path:?} is not in the index"));
    index.get(id).unwrap().size()
}

fn write_file(path: &Path, len: u64) {
    let mut f = File::create(path).unwrap();
    let chunk = vec![0xABu8; 64 * 1024];
    let mut left = len;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        f.write_all(&chunk[..n]).unwrap();
        left -= n as u64;
    }
    f.sync_all().unwrap();
}

/// A temporary folder with its real path, because `/var` is a symbolic link on macOS.
fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

#[test]
fn folder_totals_and_counts() {
    let (_guard, root) = temp();
    fs::create_dir_all(root.join("a/b")).unwrap();
    write_file(&root.join("a/x"), MIB);
    write_file(&root.join("a/b/y"), 2 * MIB);
    write_file(&root.join("z"), MIB);

    let result = run(&root);
    let index = &result.index;
    assert!(!result.cancelled);
    assert!(result.issues.is_empty(), "{:?}", result.issues);
    assert_eq!(index.entry_count(), 6);
    assert_eq!(index.path(index.root()).unwrap(), root);

    let b = size_of(index, &root.join("a/b"));
    let a = size_of(index, &root.join("a"));
    assert!(b >= 2 * MIB);
    assert!(a >= b + MIB);
    assert!(index.total_size() >= a + MIB);
}

#[test]
fn sparse_file_counts_allocated_blocks_only() {
    let (_guard, root) = temp();
    let f = File::create(root.join("sparse")).unwrap();
    f.set_len(1024 * MIB).unwrap();

    let result = run(&root);
    assert!(size_of(&result.index, &root.join("sparse")) < MIB);
}

#[test]
fn hard_links_count_once() {
    let (_guard, root) = temp();
    write_file(&root.join("orig"), 4 * MIB);
    fs::hard_link(root.join("orig"), root.join("link")).unwrap();

    let result = run(&root);
    let index = &result.index;
    let sizes = [
        size_of(index, &root.join("orig")),
        size_of(index, &root.join("link")),
    ];
    assert!(sizes.contains(&0), "{sizes:?}");
    assert!(sizes.iter().sum::<u64>() >= 4 * MIB);
    assert!(index.total_size() < 5 * MIB);
}

#[cfg(target_os = "macos")]
#[test]
fn apfs_clones_count_once() {
    let (_guard, root) = temp();
    write_file(&root.join("orig"), 8 * MIB);
    let status = std::process::Command::new("cp")
        .arg("-c")
        .arg(root.join("orig"))
        .arg(root.join("clone"))
        .status()
        .unwrap();
    if !status.success() {
        eprintln!("skipped: the temporary folder does not support clones");
        return;
    }

    let result = run(&root);
    let index = &result.index;
    let orig = size_of(index, &root.join("orig"));
    let clone = size_of(index, &root.join("clone"));
    assert!(orig + clone >= 8 * MIB, "{orig} + {clone}");
    assert!(orig + clone < 9 * MIB, "{orig} + {clone}");
}

#[test]
fn symlinks_are_not_followed() {
    let (_guard, root) = temp();
    let (_outside_guard, outside) = temp();
    write_file(&outside.join("big"), 8 * MIB);
    fs::create_dir(root.join("d")).unwrap();
    symlink(outside.join("big"), root.join("file_link")).unwrap();
    symlink(&outside, root.join("dir_link")).unwrap();
    symlink(&root, root.join("d/loop")).unwrap();

    let result = run(&root);
    let index = &result.index;
    assert!(result.issues.is_empty(), "{:?}", result.issues);
    assert!(index.total_size() < MIB);
    for (id, e) in index.iter() {
        if e.kind() == EntryKind::Symlink {
            assert_eq!(index.children(id).count(), 0);
        }
    }
    assert_eq!(index.entry_count(), 5);
}

#[test]
fn unreadable_paths_are_recorded() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root can read every folder");
        return;
    }
    let (_guard, root) = temp();
    let locked = root.join("locked");
    fs::create_dir(&locked).unwrap();
    write_file(&locked.join("secret"), MIB);
    write_file(&root.join("ok"), MIB);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    let result = run(&root);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(result.issues.len(), 1, "{:?}", result.issues);
    assert_eq!(result.issues[0].path, locked);
    assert!(size_of(&result.index, &root.join("ok")) >= MIB);
    assert!(!result.cancelled);
}

#[test]
fn missing_root_is_an_error() {
    let (_guard, root) = temp();
    assert!(
        scan(
            &root.join("nope"),
            &ScanOptions::default(),
            &CancelToken::new(),
            None
        )
        .is_err()
    );
}

#[test]
fn file_root() {
    let (_guard, root) = temp();
    write_file(&root.join("f"), MIB);
    let result = run(&root.join("f"));
    assert_eq!(result.index.entry_count(), 1);
    assert!(result.index.total_size() >= MIB);
}

#[test]
fn cancel_stops_the_scan() {
    let (_guard, root) = temp();
    for i in 0..20 {
        let d = root.join(format!("d{i}"));
        fs::create_dir(&d).unwrap();
        File::create(d.join("f")).unwrap();
    }
    let cancel = CancelToken::new();
    cancel.cancel();
    let result = scan(&root, &ScanOptions::default(), &cancel, None).unwrap();
    assert!(result.cancelled);
    assert!(result.index.entry_count() < 41);
}

#[test]
fn progress_reports_the_final_counts() {
    let (_guard, root) = temp();
    fs::create_dir(root.join("d")).unwrap();
    write_file(&root.join("d/f"), MIB);
    write_file(&root.join("g"), MIB);

    let (tx, rx) = mpsc::channel();
    let result = scan(
        &root,
        &ScanOptions::default(),
        &CancelToken::new(),
        Some(&tx),
    )
    .unwrap();
    drop(tx);
    let last = rx.iter().last().expect("no progress event");
    assert_eq!(last.files, 2);
    assert_eq!(last.dirs, 2);
    assert_eq!(last.bytes, result.index.total_size());
}

#[test]
fn single_thread_gives_the_same_result() {
    let (_guard, root) = temp();
    for i in 0..10 {
        let d = root.join(format!("d{i}/e"));
        fs::create_dir_all(&d).unwrap();
        write_file(&d.join("f"), 64 * 1024);
    }
    let many = run(&root);
    let one = scan(
        &root,
        &ScanOptions {
            threads: 1,
            ..ScanOptions::default()
        },
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert_eq!(many.index.entry_count(), one.index.entry_count());
    assert_eq!(many.index.total_size(), one.index.total_size());
}
