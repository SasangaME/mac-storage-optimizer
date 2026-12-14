//! Tests for `cleaner::plan`, the Dry Run (FR-32, FR-33, FR-34). Each test uses a temporary
//! folder as the home folder.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};

use common::{Locked, MIB, is_root, temp, write_file};
use mso_core::cleaner::{CleanRequest, CleanerOptions, Method, Plan, PlanRefusal, plan};
use mso_core::index::EntryKind;
use mso_core::scanner::CancelToken;

/// A fake home folder with some files to remove.
fn home() -> (tempfile::TempDir, PathBuf, CleanerOptions) {
    let (dir, root) = temp();
    let home = root.join("home");
    fs::create_dir_all(home.join("Documents")).unwrap();
    fs::create_dir_all(home.join("Library/Caches/com.example.app/sub")).unwrap();
    fs::create_dir_all(home.join("Library/Keychains")).unwrap();
    fs::create_dir_all(home.join("Downloads")).unwrap();
    write_file(&home.join("Library/Caches/com.example.app/a"), MIB);
    write_file(&home.join("Library/Caches/com.example.app/sub/b"), 2 * MIB);
    write_file(&home.join("Downloads/setup.dmg"), 3 * MIB);
    write_file(&home.join("Documents/report.pdf"), MIB);
    write_file(&home.join("Library/Keychains/login.keychain-db"), MIB);
    let options = CleanerOptions::for_home(&home);
    (dir, home, options)
}

fn run(options: &CleanerOptions, paths: &[PathBuf]) -> Plan {
    let request = CleanRequest {
        paths: paths.to_vec(),
        method: Method::Trash,
    };
    plan(&request, options, &CancelToken::new())
}

fn refusal<'a>(plan: &'a Plan, path: &Path) -> &'a PlanRefusal {
    plan.refused
        .iter()
        .find(|(p, _)| p == path)
        .map(|(_, r)| r)
        .unwrap_or_else(|| panic!("{path:?} is not refused: {plan:#?}"))
}

/// Path, kind, length, mode, inode, and date of last change of everything below `root`.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (bool, u64, u32, u64, i64, i64)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        let md = fs::symlink_metadata(&p).unwrap();
        if md.is_dir() {
            for e in fs::read_dir(&p).unwrap() {
                stack.push(e.unwrap().path());
            }
        }
        out.insert(
            p,
            (
                md.is_dir(),
                md.len(),
                md.mode(),
                md.ino(),
                md.mtime(),
                md.mtime_nsec(),
            ),
        );
    }
    out
}

#[test]
fn dry_run_does_not_change_the_disk() {
    let (dir, home, options) = home();
    let root = home.parent().unwrap().to_path_buf();
    symlink(home.join("Documents"), home.join("Downloads/docs-link")).unwrap();
    let before = snapshot(&root);

    let p = run(
        &options,
        &[
            home.join("Library/Caches/com.example.app"),
            home.join("Downloads/setup.dmg"),
            home.join("Downloads/docs-link"),
            home.join("Documents"),
            home.join("Library/Keychains/login.keychain-db"),
            home.join("no-such-file"),
        ],
    );
    assert_eq!(p.items.len(), 3, "{p:#?}");

    assert_eq!(snapshot(&root), before);
    assert!(!options.log_path.exists(), "the Dry Run wrote the log");
    assert!(!options.log_path.parent().unwrap().exists());
    drop(dir);
}

#[test]
fn totals_are_the_sum_of_the_items() {
    let (_dir, home, options) = home();
    let p = run(
        &options,
        &[
            home.join("Library/Caches/com.example.app"),
            home.join("Downloads/setup.dmg"),
        ],
    );
    assert!(p.refused.is_empty(), "{p:#?}");
    assert_eq!(p.method, Method::Trash);
    assert_eq!(p.files, 3);
    assert_eq!(p.items[0].kind, EntryKind::Dir);
    assert_eq!(p.items[0].files, 2);
    assert!(p.items[0].bytes >= 3 * MIB);
    assert_eq!(p.items[1].kind, EntryKind::File);
    assert_eq!(p.items[1].files, 1);
    assert_eq!(p.items[1].bytes, 3 * MIB);
    assert_eq!(p.bytes, p.items.iter().map(|i| i.bytes).sum::<u64>());
    assert!(!p.cancelled);
}

#[test]
fn protected_paths_are_refused_and_not_counted() {
    let (_dir, home, options) = home();
    let keychain = home.join("Library/Keychains/login.keychain-db");
    let documents = home.join("Documents");
    let p = run(&options, &[keychain.clone(), documents.clone()]);
    assert!(p.items.is_empty());
    assert_eq!((p.files, p.bytes), (0, 0));
    assert!(matches!(refusal(&p, &keychain), PlanRefusal::Protected(_)));
    assert!(matches!(refusal(&p, &documents), PlanRefusal::Protected(_)));
}

#[test]
fn a_file_in_a_protected_folder_can_be_planned() {
    let (_dir, home, options) = home();
    let p = run(&options, &[home.join("Documents/report.pdf")]);
    assert_eq!(p.items.len(), 1, "{p:#?}");
}

#[test]
fn missing_paths_are_refused() {
    let (_dir, home, options) = home();
    let gone = home.join("Downloads/gone.dmg");
    let p = run(&options, std::slice::from_ref(&gone));
    assert!(matches!(refusal(&p, &gone), PlanRefusal::NotFound));
}

#[test]
fn a_path_inside_a_selected_folder_is_refused() {
    let (_dir, home, options) = home();
    let folder = home.join("Library/Caches/com.example.app");
    let inner = folder.join("sub/b");
    // The inner path comes first: the folder still wins.
    let p = run(&options, &[inner.clone(), folder.clone()]);
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].path, folder);
    match refusal(&p, &inner) {
        PlanRefusal::Inside(upper) => assert_eq!(upper, &folder),
        r => panic!("{r}"),
    }
    assert_eq!(p.bytes, p.items[0].bytes);
}

#[test]
fn the_same_path_two_times_is_counted_one_time() {
    let (_dir, home, options) = home();
    let dmg = home.join("Downloads/setup.dmg");
    let other_case = home.join("Downloads/SETUP.DMG");
    let p = run(&options, &[dmg.clone(), other_case.clone()]);
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.bytes, 3 * MIB);
    assert!(matches!(refusal(&p, &other_case), PlanRefusal::Duplicate));
}

#[test]
fn a_symbolic_link_is_the_link_not_its_target() {
    let (_dir, home, options) = home();
    let link = home.join("Downloads/cache-link");
    symlink(home.join("Library/Caches/com.example.app"), &link).unwrap();
    let p = run(&options, std::slice::from_ref(&link));
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].path, link);
    assert_eq!(p.items[0].kind, EntryKind::Symlink);
    assert_eq!(p.items[0].files, 1);
    assert!(p.bytes < MIB, "the target was counted: {}", p.bytes);
}

#[test]
fn a_path_through_a_link_is_resolved() {
    let (_dir, home, options) = home();
    let link = home.parent().unwrap().join("home-link");
    symlink(&home, &link).unwrap();
    let p = run(&options, &[link.join("Downloads/setup.dmg")]);
    assert_eq!(p.items[0].path, home.join("Downloads/setup.dmg"));
    let p = run(&options, &[link.join("Documents")]);
    assert!(p.items.is_empty());
}

#[test]
fn unreadable_folders_inside_an_item_are_issues() {
    if is_root() {
        return;
    }
    let (_dir, home, options) = home();
    let folder = home.join("Library/Caches/com.example.app");
    let _lock = Locked::new(&folder.join("sub"), 0o000);
    let p = run(&options, std::slice::from_ref(&folder));
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.issues.len(), 1, "{p:#?}");
    assert_eq!(p.issues[0].path, folder.join("sub"));
}

#[test]
fn a_cancelled_plan_says_so() {
    let (_dir, home, options) = home();
    let cancel = CancelToken::new();
    cancel.cancel();
    let request = CleanRequest {
        paths: vec![home.join("Downloads/setup.dmg")],
        method: Method::Permanent,
    };
    let p = plan(&request, &options, &cancel);
    assert!(p.cancelled);
    assert!(p.items.is_empty());
    assert_eq!(p.method, Method::Permanent);
}

#[test]
fn an_empty_request_gives_an_empty_plan() {
    let (_dir, _home, options) = home();
    let p = run(&options, &[]);
    assert!(p.items.is_empty() && p.refused.is_empty());
    assert_eq!((p.files, p.bytes), (0, 0));
}
