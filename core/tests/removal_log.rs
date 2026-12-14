//! Tests for the removal log (FR-35). Each test writes the log in a temporary folder.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use common::{Locked, is_root, temp};
use mso_core::cleaner::Method;
use mso_core::cleaner::log::{LogRecord, LogResult, RemovalLog};
use serde_json::{Value, json};

fn record(path: &str, result: LogResult) -> LogRecord {
    LogRecord {
        time: 1_765_706_405, // 2025-12-14T10:00:05Z
        method: Method::Trash,
        path: PathBuf::from(path),
        files: 3,
        bytes: 4096,
        result,
    }
}

fn lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn one_line_for_each_item() {
    let (_dir, root) = temp();
    let path = root.join("removals.jsonl");
    let mut log = RemovalLog::open(&path).unwrap();
    log.append(&record(
        "/Users/a/Downloads/setup.dmg",
        LogResult::Removed {
            trash_path: Some("/Users/a/.Trash/setup.dmg".into()),
        },
    ))
    .unwrap();
    log.append(&LogRecord {
        method: Method::Permanent,
        ..record(
            "/Users/a/Library/Caches/x",
            LogResult::Failed {
                error: "Operation not permitted".into(),
            },
        )
    })
    .unwrap();

    let text = fs::read_to_string(&path).unwrap();
    assert!(text.ends_with('\n'));
    assert_eq!(
        lines(&path),
        vec![
            json!({
                "time": "2025-12-14T10:00:05Z",
                "method": "trash",
                "path": "/Users/a/Downloads/setup.dmg",
                "trash_path": "/Users/a/.Trash/setup.dmg",
                "files": 3,
                "bytes": 4096,
                "result": "removed",
            }),
            json!({
                "time": "2025-12-14T10:00:05Z",
                "method": "permanent",
                "path": "/Users/a/Library/Caches/x",
                "files": 3,
                "bytes": 4096,
                "result": "failed",
                "error": "Operation not permitted",
            }),
        ]
    );
}

#[test]
fn a_permanent_removal_has_no_trash_path() {
    let (_dir, root) = temp();
    let path = root.join("removals.jsonl");
    let mut log = RemovalLog::open(&path).unwrap();
    log.append(&LogRecord {
        method: Method::Permanent,
        ..record("/x", LogResult::Removed { trash_path: None })
    })
    .unwrap();
    let line = &lines(&path)[0];
    assert_eq!(line["result"], "removed");
    assert!(line.get("trash_path").is_none());
    assert!(line.get("error").is_none());
}

#[test]
fn the_log_is_appended_to_not_replaced() {
    let (_dir, root) = temp();
    let path = root.join("removals.jsonl");
    for _ in 0..2 {
        let mut log = RemovalLog::open(&path).unwrap();
        log.append(&record("/x", LogResult::Removed { trash_path: None }))
            .unwrap();
    }
    assert_eq!(lines(&path).len(), 2);
}

#[test]
fn a_path_that_is_not_utf8_is_kept_as_bytes() {
    let (_dir, root) = temp();
    let path = root.join("removals.jsonl");
    let name = OsStr::from_bytes(b"/tmp/bad-\xff-name");
    let trash = OsStr::from_bytes(b"/tmp/.Trash/bad-\xff-name");
    let mut log = RemovalLog::open(&path).unwrap();
    log.append(&LogRecord {
        path: PathBuf::from(name),
        ..record(
            "",
            LogResult::Removed {
                trash_path: Some(PathBuf::from(trash)),
            },
        )
    })
    .unwrap();
    let line = &lines(&path)[0];
    assert!(line.get("path").is_none());
    assert!(line.get("trash_path").is_none());
    let bytes = |v: &Value| -> Vec<u8> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|b| b.as_u64().unwrap() as u8)
            .collect()
    };
    assert_eq!(bytes(&line["path_bytes"]), name.as_bytes());
    assert_eq!(bytes(&line["trash_path_bytes"]), trash.as_bytes());
}

#[test]
fn the_folders_are_made_and_only_the_user_can_read() {
    let (_dir, root) = temp();
    let folder = root.join("Library/Application Support/MacStorageOptimizer");
    let path = folder.join("removals.jsonl");
    let log = RemovalLog::open(&path).unwrap();
    assert_eq!(log.path(), path);
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&folder), 0o700);
}

#[test]
fn a_log_that_cannot_be_written_is_an_error() {
    if is_root() {
        return;
    }
    let (_dir, root) = temp();
    let folder = root.join("locked");
    fs::create_dir(&folder).unwrap();
    let _lock = Locked::new(&folder, 0o500);
    assert!(RemovalLog::open(&folder.join("removals.jsonl")).is_err());
    // A file where the folder must be.
    fs::write(root.join("file"), b"x").unwrap();
    assert!(RemovalLog::open(&root.join("file/removals.jsonl")).is_err());
}

#[test]
fn a_symbolic_link_as_the_log_is_refused() {
    let (_dir, root) = temp();
    let target = root.join("other");
    fs::write(&target, b"keep").unwrap();
    let path = root.join("removals.jsonl");
    symlink(&target, &path).unwrap();
    assert!(RemovalLog::open(&path).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"keep");
}
