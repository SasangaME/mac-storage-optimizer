//! Tests for emptying the Trash (FR-18, FR-31). Each test uses a temporary folder as the home
//! folder, so the real Trash is never read or changed.

mod common;

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::PathBuf;

use common::{Locked, MIB, is_root, snapshot, temp, write_file};
use mso_core::cleaner::trash::FolderTrash;
use mso_core::cleaner::{
    CleanError, CleanIssue, CleanerOptions, Confirmation, Method, Plan, PlanRefusal, PlannedItem,
    empty_trash_plan, execute,
};
use mso_core::index::EntryKind;
use mso_core::scanner::CancelToken;

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    options: CleanerOptions,
}

impl Setup {
    /// A home folder whose Trash has a file, a folder, and a link to a folder outside the Trash.
    /// Permanent removal is off in the settings, as by default.
    fn new() -> Self {
        let (dir, root) = temp();
        let home = root.join("home");
        let trash = home.join(".Trash");
        fs::create_dir_all(trash.join("old project/src")).unwrap();
        fs::create_dir_all(home.join("Work")).unwrap();
        write_file(&trash.join("movie.mov"), 2 * MIB);
        write_file(&trash.join("old project/src/main.rs"), MIB);
        write_file(&home.join("Work/keep.txt"), MIB);
        symlink(home.join("Work"), trash.join("work-link")).unwrap();
        let options = CleanerOptions::for_home(&home);
        assert!(!options.allow_permanent);
        Self {
            _dir: dir,
            root,
            home,
            options,
        }
    }

    fn trash(&self) -> PathBuf {
        self.home.join(".Trash")
    }

    /// Not used by an empty-Trash plan: it removes permanently.
    fn unused_trash(&self) -> FolderTrash {
        FolderTrash::new(self.root.join("unused"))
    }
}

fn confirm(p: &Plan) -> Confirmation {
    Confirmation {
        files: p.files,
        bytes: p.bytes,
    }
}

#[test]
fn the_plan_has_each_child_and_changes_nothing() {
    let s = Setup::new();
    let before = snapshot(&s.root);
    let p = empty_trash_plan(&s.options, &CancelToken::new());
    assert!(p.empty_trash);
    assert_eq!(p.method, Method::Permanent);
    assert!(p.refused.is_empty(), "{p:#?}");
    let mut names: Vec<_> = p
        .items
        .iter()
        .map(|i| i.path.file_name().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["movie.mov", "old project", "work-link"]);
    assert_eq!(p.files, 3);
    assert!(p.bytes >= 3 * MIB);
    assert_eq!(snapshot(&s.root), before);
    assert!(!s.options.log_path.exists());
}

#[test]
fn emptying_removes_the_children_and_keeps_the_trash_folder() {
    let s = Setup::new();
    let p = empty_trash_plan(&s.options, &CancelToken::new());
    // The permanent-removal setting is off: emptying the Trash does not need it.
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.unused_trash(),
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(report.failed.is_empty(), "{report:#?}");
    assert_eq!(report.removed.len(), 3);
    assert_eq!(report.bytes_freed, p.bytes);
    assert_eq!(report.bytes_in_trash, 0);
    assert!(s.trash().is_dir());
    assert_eq!(fs::read_dir(s.trash()).unwrap().count(), 0);
    // The link went, not its target.
    assert!(s.home.join("Work/keep.txt").exists());

    let log = fs::read_to_string(&s.options.log_path).unwrap();
    assert_eq!(log.lines().count(), 3);
    assert!(log.lines().all(|l| l.contains(r#""method":"permanent""#)));
}

#[test]
fn emptying_without_the_second_confirmation_changes_nothing() {
    let s = Setup::new();
    let p = empty_trash_plan(&s.options, &CancelToken::new());
    let before = snapshot(&s.root);
    let err = execute(
        &p,
        confirm(&p),
        None,
        &s.options,
        &s.unused_trash(),
        &CancelToken::new(),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, CleanError::NoSecondConfirmation), "{err}");
    assert_eq!(snapshot(&s.root), before);
}

#[test]
fn no_trash_folder_gives_an_empty_plan() {
    let s = Setup::new();
    fs::remove_dir_all(s.trash()).unwrap();
    let p = empty_trash_plan(&s.options, &CancelToken::new());
    assert!(p.items.is_empty() && p.refused.is_empty());
    assert_eq!((p.files, p.bytes), (0, 0));
}

#[test]
fn a_trash_that_cannot_be_read_is_refused() {
    if is_root() {
        return;
    }
    let s = Setup::new();
    let _lock = Locked::new(&s.trash(), 0o000);
    let p = empty_trash_plan(&s.options, &CancelToken::new());
    assert!(p.items.is_empty());
    assert_eq!(p.refused.len(), 1);
    assert_eq!(p.refused[0].0, s.trash());
    assert!(matches!(p.refused[0].1, PlanRefusal::Unreadable(_)));
}

#[test]
fn an_empty_trash_plan_made_by_hand_removes_only_trash_items() {
    let s = Setup::new();
    let keep = s.home.join("Work/keep.txt");
    let md = fs::symlink_metadata(&keep).unwrap();
    let p = Plan {
        method: Method::Permanent,
        items: vec![PlannedItem {
            path: keep.clone(),
            kind: EntryKind::File,
            files: 1,
            bytes: md.blocks() * 512,
            dev: md.dev(),
            ino: md.ino(),
        }],
        refused: Vec::new(),
        issues: Vec::new(),
        files: 1,
        bytes: md.blocks() * 512,
        cancelled: false,
        empty_trash: true,
    };
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.unused_trash(),
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(report.removed.is_empty());
    assert!(matches!(report.failed[0].1, CleanIssue::NotInTrash));
    assert!(keep.exists());
}

#[test]
fn the_trash_folder_itself_is_never_an_item() {
    let s = Setup::new();
    let p = empty_trash_plan(&s.options, &CancelToken::new());
    assert!(p.items.iter().all(|i| i.path != s.trash()));
}
