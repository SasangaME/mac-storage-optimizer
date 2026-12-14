//! Tests for `cleaner::execute` with the Trash (FR-30, FR-32, FR-33, FR-35, FR-36).
//!
//! The tests use `FolderTrash`, a folder in the temporary folder, so they never fill the real
//! Trash. Only `system_trash_moves_a_file`, which is ignored by default, uses the real Trash.

mod common;

use std::cell::Cell;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use common::{MIB, snapshot, temp, write_file};
use mso_core::cleaner::trash::{FolderTrash, SystemTrash, Trash};
use mso_core::cleaner::{
    CleanError, CleanIssue, CleanRequest, CleanerOptions, Confirmation, Method, Plan, PlannedItem,
    execute, plan,
};
use mso_core::index::EntryKind;
use mso_core::scanner::CancelToken;

struct Setup {
    _dir: tempfile::TempDir,
    home: PathBuf,
    options: CleanerOptions,
    trash: FolderTrash,
}

impl Setup {
    fn new() -> Self {
        let (dir, root) = temp();
        let home = root.join("home");
        let trash = root.join("trash");
        for d in [
            "Documents",
            "Downloads",
            "Library/Caches/app/sub",
            "Library/Keychains",
        ] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        fs::create_dir(&trash).unwrap();
        write_file(&home.join("Library/Caches/app/a"), MIB);
        write_file(&home.join("Library/Caches/app/sub/b"), MIB);
        write_file(&home.join("Downloads/setup.dmg"), 2 * MIB);
        write_file(&home.join("Downloads/old.zip"), MIB);
        write_file(&home.join("Library/Keychains/login.keychain-db"), MIB);
        let options = CleanerOptions::for_home(&home);
        Self {
            _dir: dir,
            home,
            options,
            trash: FolderTrash::new(trash),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.home.join(rel)
    }

    fn plan(&self, rels: &[&str]) -> Plan {
        let request = CleanRequest {
            paths: rels.iter().map(|r| self.path(r)).collect(),
            method: Method::Trash,
        };
        plan(&request, &self.options, &CancelToken::new())
    }

    fn root(&self) -> &Path {
        self.home.parent().unwrap()
    }

    fn log_lines(&self) -> Vec<serde_json::Value> {
        fs::read_to_string(&self.options.log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

fn confirm(p: &Plan) -> Confirmation {
    Confirmation {
        files: p.files,
        bytes: p.bytes,
    }
}

#[test]
fn items_go_to_the_trash_and_the_log() {
    let s = Setup::new();
    let p = s.plan(&["Library/Caches/app", "Downloads/setup.dmg"]);
    assert_eq!(p.items.len(), 2);
    let (tx, rx) = mpsc::channel();
    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        Some(&tx),
    )
    .unwrap();

    assert!(report.failed.is_empty(), "{report:#?}");
    assert_eq!(report.removed.len(), 2);
    assert_eq!(report.bytes_in_trash, p.bytes);
    assert_eq!(report.bytes_freed, 0);
    assert!(!report.cancelled && report.log_error.is_none());

    assert!(!s.path("Library/Caches/app").exists());
    assert!(!s.path("Downloads/setup.dmg").exists());
    let in_trash = s.trash.folder().join("app");
    assert_eq!(
        report.removed[0].trash_path.as_deref(),
        Some(in_trash.as_path())
    );
    assert!(in_trash.join("sub/b").exists());
    assert!(s.trash.folder().join("setup.dmg").exists());

    let lines = s.log_lines();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["method"], "trash");
    assert_eq!(lines[0]["result"], "removed");
    assert_eq!(
        lines[0]["path"],
        s.path("Library/Caches/app").to_str().unwrap()
    );
    assert_eq!(lines[0]["trash_path"], in_trash.to_str().unwrap());
    assert_eq!(lines[0]["files"], 2);

    let events: Vec<_> = rx.try_iter().collect();
    assert_eq!(events.len(), 2);
    assert_eq!((events[1].done, events[1].total), (1, 2));
}

#[test]
fn a_name_that_is_already_in_the_trash_gets_a_number() {
    let s = Setup::new();
    write_file(&s.trash.folder().join("setup.dmg"), 1);
    let p = s.plan(&["Downloads/setup.dmg"]);
    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    let moved = s.trash.folder().join("setup.dmg 2");
    assert_eq!(
        report.removed[0].trash_path.as_deref(),
        Some(moved.as_path())
    );
    assert_eq!(fs::metadata(&moved).unwrap().len(), 2 * MIB);
    assert_eq!(
        fs::metadata(s.trash.folder().join("setup.dmg"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_wrong_confirmation_changes_nothing() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg", "Downloads/old.zip"]);
    let before = snapshot(s.root());
    for wrong in [
        Confirmation {
            files: p.files - 1,
            bytes: p.bytes,
        },
        Confirmation {
            files: p.files,
            bytes: p.bytes + 1,
        },
        Confirmation { files: 0, bytes: 0 },
    ] {
        let err = execute(&p, wrong, &s.options, &s.trash, &CancelToken::new(), None).unwrap_err();
        assert!(matches!(err, CleanError::Mismatch { .. }), "{err}");
    }
    assert_eq!(snapshot(s.root()), before);
    assert!(!s.options.log_path.exists());
}

#[test]
fn a_cancelled_plan_is_refused() {
    let s = Setup::new();
    let cancel = CancelToken::new();
    cancel.cancel();
    let request = CleanRequest {
        paths: vec![s.path("Downloads/setup.dmg")],
        method: Method::Trash,
    };
    let p = plan(&request, &s.options, &cancel);
    assert!(p.cancelled);
    let err = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, CleanError::IncompletePlan));
    assert!(s.path("Downloads/setup.dmg").exists());
}

#[test]
fn permanent_removal_is_refused_for_now() {
    let s = Setup::new();
    let request = CleanRequest {
        paths: vec![s.path("Downloads/setup.dmg")],
        method: Method::Permanent,
    };
    let p = plan(&request, &s.options, &CancelToken::new());
    let mut options = s.options.clone();
    options.allow_permanent = true;
    let err = execute(
        &p,
        confirm(&p),
        &options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, CleanError::PermanentNotAllowed));
    assert!(s.path("Downloads/setup.dmg").exists());
}

#[test]
fn nothing_is_removed_if_the_log_cannot_be_opened() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg"]);
    let mut options = s.options.clone();
    // A file where the log folder must be.
    let blocker = s.root().join("blocker");
    fs::write(&blocker, b"x").unwrap();
    options.log_path = blocker.join("removals.jsonl");
    let before = snapshot(s.root());
    let err = execute(
        &p,
        confirm(&p),
        &options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap_err();
    assert!(matches!(err, CleanError::Log(_)));
    assert_eq!(snapshot(s.root()), before);
}

#[test]
fn a_protected_path_in_a_plan_made_by_hand_is_not_removed() {
    let s = Setup::new();
    let keychain = s.path("Library/Keychains/login.keychain-db");
    let docs = s.path("Documents");
    let item = |path: &Path| {
        let md = fs::symlink_metadata(path).unwrap();
        use std::os::unix::fs::MetadataExt;
        PlannedItem {
            path: path.to_path_buf(),
            kind: if md.is_dir() {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            files: 1,
            bytes: 0,
            dev: md.dev(),
            ino: md.ino(),
        }
    };
    let p = Plan {
        method: Method::Trash,
        items: vec![item(&keychain), item(&docs)],
        refused: Vec::new(),
        issues: Vec::new(),
        files: 2,
        bytes: 0,
        cancelled: false,
    };
    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(report.removed.is_empty());
    assert_eq!(report.failed.len(), 2);
    assert!(
        report
            .failed
            .iter()
            .all(|(_, i)| matches!(i, CleanIssue::Protected(_)))
    );
    assert!(keychain.exists() && docs.exists());
    assert_eq!(fs::read_dir(s.trash.folder()).unwrap().count(), 0);
    // The refusals are in the log.
    assert!(s.log_lines().iter().all(|l| l["result"] == "failed"));
}

#[test]
fn a_file_changed_into_a_link_after_the_plan_is_not_removed() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg", "Downloads/old.zip"]);
    // After the plan, setup.dmg becomes a link to the keychain.
    let dmg = s.path("Downloads/setup.dmg");
    let keychain = s.path("Library/Keychains/login.keychain-db");
    fs::remove_file(&dmg).unwrap();
    symlink(&keychain, &dmg).unwrap();

    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, dmg);
    assert!(matches!(report.failed[0].1, CleanIssue::ChangedSincePlan));
    assert!(fs::symlink_metadata(&dmg).unwrap().file_type().is_symlink());
    assert!(keychain.exists());
    // The other item is removed.
    assert_eq!(report.removed.len(), 1);
    assert!(!s.path("Downloads/old.zip").exists());
}

#[test]
fn a_file_replaced_by_a_different_file_is_not_removed() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg"]);
    let dmg = s.path("Downloads/setup.dmg");
    let new = s.path("Downloads/new.dmg");
    write_file(&new, 10);
    fs::rename(&new, &dmg).unwrap();
    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(matches!(report.failed[0].1, CleanIssue::ChangedSincePlan));
    assert!(dmg.exists());
}

#[test]
fn a_file_that_disappeared_is_reported_and_the_rest_continue() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg", "Downloads/old.zip"]);
    fs::remove_file(s.path("Downloads/setup.dmg")).unwrap();
    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(matches!(report.failed[0].1, CleanIssue::NotFound));
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.bytes_in_trash, report.removed[0].bytes);
}

/// A Trash that fails for one name and cancels after the first move.
struct TestTrash<'a> {
    inner: &'a FolderTrash,
    fail: &'a str,
    cancel_after_first: Option<&'a CancelToken>,
    moves: Cell<usize>,
}

impl Trash for TestTrash<'_> {
    fn move_to_trash(&self, path: &Path) -> io::Result<PathBuf> {
        if path.file_name().is_some_and(|n| n == self.fail) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let out = self.inner.move_to_trash(path)?;
        self.moves.set(self.moves.get() + 1);
        if let Some(c) = self.cancel_after_first {
            c.cancel();
        }
        Ok(out)
    }
}

#[test]
fn a_trash_error_is_reported_and_the_rest_continue() {
    let s = Setup::new();
    let p = s.plan(&["Downloads/setup.dmg", "Downloads/old.zip"]);
    let trash = TestTrash {
        inner: &s.trash,
        fail: "setup.dmg",
        cancel_after_first: None,
        moves: Cell::new(0),
    };
    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert!(
        matches!(&report.failed[0].1, CleanIssue::Trash(e) if e.kind() == io::ErrorKind::PermissionDenied)
    );
    assert_eq!(report.removed.len(), 1);
    let lines = s.log_lines();
    assert_eq!(lines[0]["result"], "failed");
    assert_eq!(lines[1]["result"], "removed");
}

#[test]
fn cancel_stops_between_items() {
    let s = Setup::new();
    let p = s.plan(&[
        "Downloads/setup.dmg",
        "Downloads/old.zip",
        "Library/Caches/app",
    ]);
    let cancel = CancelToken::new();
    let trash = TestTrash {
        inner: &s.trash,
        fail: "",
        cancel_after_first: Some(&cancel),
        moves: Cell::new(0),
    };
    let report = execute(&p, confirm(&p), &s.options, &trash, &cancel, None).unwrap();
    assert!(report.cancelled);
    assert_eq!(trash.moves.get(), 1);
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.failed.len(), 2);
    assert!(
        report
            .failed
            .iter()
            .all(|(_, i)| matches!(i, CleanIssue::Cancelled))
    );
    assert!(s.path("Downloads/old.zip").exists());
    // Only the item that was tried is in the log.
    assert_eq!(s.log_lines().len(), 1);
}

#[test]
fn a_symbolic_link_is_moved_not_its_target() {
    let s = Setup::new();
    let link = s.path("Downloads/cache-link");
    symlink(s.path("Library/Caches/app"), &link).unwrap();
    let p = s.plan(&["Downloads/cache-link"]);
    let report = execute(
        &p,
        confirm(&p),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert_eq!(report.removed.len(), 1);
    let moved = s.trash.folder().join("cache-link");
    assert!(
        fs::symlink_metadata(&moved)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(s.path("Library/Caches/app/sub/b").exists());
}

/// Uses the real macOS Trash. Run it with `cargo test -- --ignored`. The file is removed from
/// the Trash at the end.
#[test]
#[ignore = "uses the real Trash"]
fn system_trash_moves_a_file() {
    let (_dir, root) = temp();
    let file = root.join("mso-trash-test.bin");
    write_file(&file, 4096);
    let moved = SystemTrash.move_to_trash(&file).unwrap();
    assert!(!file.exists());
    assert!(moved.exists(), "{moved:?}");
    assert!(
        moved
            .components()
            .any(|c| c.as_os_str() == ".Trash" || c.as_os_str() == ".Trashes")
    );
    fs::remove_file(&moved).unwrap();
}
