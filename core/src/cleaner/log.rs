//! The removal log (FR-35).
//!
//! The log is a JSON Lines file: one JSON object on each line, one line for each item that the
//! cleaner tried to remove. The default path is
//! `~/Library/Application Support/MacStorageOptimizer/removals.jsonl` (architecture §6).
//!
//! A line has these fields:
//!
//! | Field | Value |
//! |---|---|
//! | `time` | UTC time, RFC 3339, for example `2026-12-14T10:00:05Z` |
//! | `method` | `trash` or `permanent` |
//! | `path` | the path of the item, if it is valid UTF-8 |
//! | `path_bytes` | the bytes of the path, if it is not valid UTF-8 (in place of `path`) |
//! | `trash_path` | where the item is in the Trash (`trash` only, if removed) |
//! | `trash_path_bytes` | the same, if it is not valid UTF-8 (in place of `trash_path`) |
//! | `files`, `bytes` | the number of files and the space of the item, from the plan |
//! | `result` | `removed` or `failed` |
//! | `error` | why the removal failed (`failed` only) |
//!
//! The log is only appended to. Each line is written with one `write` call and then synced to
//! the disk. Only the user can read the file (mode `0600`), because it contains paths.
//! Dry Run never opens the log.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::Method;
use crate::units::format_timestamp;

/// The result of one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogResult {
    /// The item is removed. For [`Method::Trash`], the path of the item in the Trash.
    Removed { trash_path: Option<PathBuf> },
    /// The item is not removed, with the reason.
    Failed { error: String },
}

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    /// Unix time in seconds.
    pub time: i64,
    pub method: Method,
    pub path: PathBuf,
    pub files: u64,
    pub bytes: u64,
    pub result: LogResult,
}

/// An open removal log.
#[derive(Debug)]
pub struct RemovalLog {
    file: File,
    path: PathBuf,
}

impl RemovalLog {
    /// Opens the log at `path` to append to it. Makes the file and its folders if they do not
    /// exist. The cleaner opens the log before it removes anything: if this fails, nothing is
    /// removed.
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    /// The path of the log file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one line and syncs it to the disk.
    pub fn append(&mut self, record: &LogRecord) -> io::Result<()> {
        let mut line = serde_json::to_vec(&Line::from(record)).map_err(io::Error::other)?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()
    }
}

/// The JSON form of a [`LogRecord`].
#[derive(Serialize)]
struct Line<'a> {
    time: String,
    method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_bytes: Option<&'a [u8]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trash_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trash_path_bytes: Option<&'a [u8]>,
    files: u64,
    bytes: u64,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

impl<'a> From<&'a LogRecord> for Line<'a> {
    fn from(r: &'a LogRecord) -> Self {
        let (path, path_bytes) = text_or_bytes(&r.path);
        let (result, (trash_path, trash_path_bytes), error) = match &r.result {
            LogResult::Removed { trash_path } => (
                "removed",
                trash_path.as_deref().map_or((None, None), text_or_bytes),
                None,
            ),
            LogResult::Failed { error } => ("failed", (None, None), Some(error.as_str())),
        };
        Line {
            time: format_timestamp(r.time),
            method: match r.method {
                Method::Trash => "trash",
                Method::Permanent => "permanent",
            },
            path,
            path_bytes,
            trash_path,
            trash_path_bytes,
            files: r.files,
            bytes: r.bytes,
            result,
            error,
        }
    }
}

/// The path as text if it is valid UTF-8, else as bytes. Exactly one is `Some`.
fn text_or_bytes(path: &Path) -> (Option<&str>, Option<&[u8]>) {
    match path.to_str() {
        Some(s) => (Some(s), None),
        None => (None, Some(path.as_os_str().as_bytes())),
    }
}
