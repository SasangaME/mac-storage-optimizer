//! Tests for permanent removal (FR-31). Permanent removal needs the setting and the second
//! confirmation, always. Each test uses a temporary folder as the home folder.

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use common::{Locked, MIB, is_root, snapshot, temp, write_file};
use mso_core::cleaner::trash::FolderTrash;
use mso_core::cleaner::{
    CleanError, CleanIssue, CleanRequest, CleanerOptions, Confirmation, Method, Plan, execute, plan,
};
use mso_core::scanner::CancelToken;

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    options: CleanerOptions,
    trash: FolderTrash,
}

impl Setup {
    fn new() -> Self {
        let (dir, root) = temp();
        let home = root.join("home");
        let trash = root.join("trash");
        for d in ["Downloads", "Library/Caches/app/sub", "Work/project"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        fs::create_dir(&trash).unwrap();
        write_file(&home.join("Library/Caches/app/a"), MIB);
        write_file(&home.join("Library/Caches/app/sub/b"), MIB);
        write_file(&home.join("Downloads/setup.dmg"), 2 * MIB);
        write_file(&home.join("Work/project/keep.txt"), MIB);
        let mut options = CleanerOptions::for_home(&home);
        options.allow_permanent = true;
        Self {
            _dir: dir,
            root,
            home,
            options,
            trash: FolderTrash::new(trash),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.home.join(rel)
    }

    fn plan(&self, rels: &[&str], method: Method) -> Plan {
        let request = CleanRequest {
            paths: rels.iter().map(|r| self.path(r)).collect(),
            method,
        };
        plan(&request, &self.options, &CancelToken::new())
    }
}

fn confirm(p: &Plan) -> Confirmation {
    Confirmation {
        files: p.files,
        bytes: p.bytes,
    }
}

#[test]
fn permanent_removal_removes_and_frees_the_space() {
    let s = Setup::new();
    let p = s.plan(
        &["Library/Caches/app", "Downloads/setup.dmg"],
        Method::Permanent,
    );
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(report.failed.is_empty(), "{report:#?}");
    assert_eq!(report.removed.len(), 2);
    assert!(report.removed.iter().all(|r| r.trash_path.is_none()));
    assert_eq!(report.bytes_freed, p.bytes);
    assert_eq!(report.bytes_in_trash, 0);
    assert!(!s.path("Library/Caches/app").exists());
    assert!(!s.path("Downloads/setup.dmg").exists());
    // Nothing went to the Trash.
    assert_eq!(fs::read_dir(s.trash.folder()).unwrap().count(), 0);

    let log = fs::read_to_string(&s.options.log_path).unwrap();
    let lines: Vec<serde_json::Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    for l in &lines {
        assert_eq!(l["method"], "permanent");
        assert_eq!(l["result"], "removed");
        assert!(l.get("trash_path").is_none());
    }
}

#[test]
fn without_the_setting_nothing_changes() {
    let mut s = Setup::new();
    s.options.allow_permanent = false;
    let p = s.plan(&["Downloads/setup.dmg"], Method::Permanent);
    let before = snapshot(&s.root);
    let err = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, CleanError::PermanentNotAllowed), "{err}");
    assert_eq!(snapshot(&s.root), before);
}

#[test]
fn without_the_second_confirmation_nothing_changes() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg"], Method::Permanent);
    let before = snapshot(&s.root);
    let err = execute(
        &p,
        confirm(&p),
        None,
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, CleanError::NoSecondConfirmation), "{err}");
    assert_eq!(snapshot(&s.root), before);
}

#[test]
fn a_second_confirmation_for_a_different_plan_is_refused() {
    let s = Setup::new();
    let small = s.plan(&["Downloads/setup.dmg"], Method::Permanent);
    let big = s.plan(
        &["Downloads/setup.dmg", "Library/Caches/app"],
        Method::Permanent,
    );
    let before = snapshot(&s.root);
    let err = execute(
        &big,
        confirm(&big),
        Some(small.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, CleanError::WrongSecondConfirmation), "{err}");
    assert_eq!(snapshot(&s.root), before);
}

#[test]
fn a_trash_plan_with_a_second_confirmation_still_goes_to_the_trash() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg"], Method::Trash);
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert_eq!(report.bytes_freed, 0);
    assert!(s.trash.folder().join("setup.dmg").exists());
}

#[test]
fn a_symbolic_link_is_removed_not_its_target() {
    let s = Setup::new();
    let link = s.path("Downloads/work-link");
    symlink(s.path("Work/project"), &link).unwrap();
    let p = s.plan(&["Downloads/work-link"], Method::Permanent);
    execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(fs::symlink_metadata(&link).is_err());
    assert!(s.path("Work/project/keep.txt").exists());
}

#[test]
fn a_link_inside_a_removed_folder_does_not_take_its_target() {
    let s = Setup::new();
    symlink(s.path("Work"), s.path("Library/Caches/app/sub/work-link")).unwrap();
    let p = s.plan(&["Library/Caches/app"], Method::Permanent);
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(report.failed.is_empty(), "{report:#?}");
    assert!(!s.path("Library/Caches/app").exists());
    assert!(s.path("Work/project/keep.txt").exists());
}

#[test]
fn a_partly_removed_folder_is_reported_and_the_rest_continue() {
    if is_root() {
        return;
    }
    let s = Setup::new();
    // The files in `sub` cannot be removed: the folder is not writable.
    let p = s.plan(
        &["Library/Caches/app", "Downloads/setup.dmg"],
        Method::Permanent,
    );
    let sub = s.path("Library/Caches/app/sub");
    let _lock = Locked::new(&sub, 0o500);
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();

    assert_eq!(report.failed.len(), 1, "{report:#?}");
    let (path, issue) = &report.failed[0];
    assert_eq!(path, &s.path("Library/Caches/app"));
    let CleanIssue::PartlyRemoved { bytes_left, .. } = issue else {
        panic!("{issue}");
    };
    assert!(*bytes_left >= MIB, "{bytes_left}");
    assert!(sub.join("b").exists());
    // The other item is removed, and the freed space counts the removed part of the folder.
    assert_eq!(report.removed.len(), 1);
    let folder_bytes = p.items[0].bytes;
    assert_eq!(
        report.bytes_freed,
        report.removed[0].bytes + folder_bytes - bytes_left
    );
}

#[test]
fn a_protected_path_is_not_removed_permanently() {
    let s = Setup::new();
    let docs = s.path("Documents");
    fs::create_dir(&docs).unwrap();
    let request = CleanRequest {
        paths: vec![
            docs.clone(),
            s.home.clone(),
            Path::new("/usr/bin").to_path_buf(),
        ],
        method: Method::Permanent,
    };
    let p = plan(&request, &s.options, &CancelToken::new());
    assert!(p.items.is_empty());
    assert_eq!(p.refused.len(), 3);
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(report.removed.is_empty());
    assert!(docs.exists());
}
