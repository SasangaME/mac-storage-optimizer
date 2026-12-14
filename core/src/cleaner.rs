//! The cleaner: the only module that removes files (FR-30 to FR-36).
//!
//! A removal has two steps:
//!
//! 1. [`plan`] reads the disk and never changes it. Its result is the Dry Run (FR-34): the
//!    items that the cleaner will remove, the paths that it refuses with the reason, and the
//!    number of files and bytes that the user confirms (FR-32).
//! 2. `execute` (not yet written, M3 step 4) removes the items of a confirmed plan.
//!
//! Dry Run is only step 1. It never calls the code that removes, so it cannot change the disk.
//! It does not write the removal log ([`log`]) either.
//!
//! # What `plan` refuses
//!
//! - A protected path (FR-33). Refer to [`crate::protected`].
//! - A path that does not exist (NFR-8).
//! - A path that is given two times, or that is inside a different path of the request.
//!   The upper path is kept, so no size is counted two times.
//! - A folder that contains a different volume. The cleaner does not remove across volumes.
//!
//! # Sizes
//!
//! A folder is measured with the scanner ([`crate::scanner::scan`]), so hard links inside it
//! and APFS clones inside it are counted one time. A file, a symbolic link, or another entry
//! is measured with `lstat`: a symbolic link counts as the link, not its target.
//!
//! The total can be too large, never too small:
//!
//! - Each item is measured separately. A file with a hard link in a different item is counted
//!   in each item.
//! - Removing one link of a file with more hard links, or a clone, frees less than its size.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub mod log;

use crate::index::EntryKind;
use crate::protected::{self, ProtectedPaths};
use crate::scanner::{self, CancelToken, ScanIssue, ScanOptions};

/// How the cleaner removes the items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// Move to the Trash. The default (FR-30).
    Trash,
    /// Remove permanently. Needs the setting and a second confirmation (FR-31).
    Permanent,
}

/// The paths that the user selected, and the removal method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanRequest {
    pub paths: Vec<PathBuf>,
    pub method: Method,
}

/// Settings for the cleaner.
#[derive(Debug, Clone)]
pub struct CleanerOptions {
    /// The paths that the cleaner never removes.
    pub protected: ProtectedPaths,
    /// The removal log (FR-35). `plan` never writes it.
    pub log_path: PathBuf,
    /// Permanent removal is turned on in the settings (FR-31).
    pub allow_permanent: bool,
}

impl CleanerOptions {
    /// The defaults for `home`: the built-in protected paths, the log in
    /// `~/Library/Application Support/MacStorageOptimizer/removals.jsonl`, and no permanent
    /// removal. Tests give a temporary folder as `home`.
    pub fn for_home(home: &Path) -> Self {
        Self {
            protected: ProtectedPaths::for_home(home),
            log_path: home.join("Library/Application Support/MacStorageOptimizer/removals.jsonl"),
            allow_permanent: false,
        }
    }
}

/// One item that the cleaner will remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedItem {
    /// The path to remove: the symbolic links of its parent folder are resolved.
    pub path: PathBuf,
    pub kind: EntryKind,
    /// Entries that are not folders, the item included if it is not a folder.
    pub files: u64,
    /// The space that the item uses on the disk.
    pub bytes: u64,
    /// Device and inode at plan time. `execute` compares them, so that it does not remove a
    /// different file at the same path.
    pub dev: u64,
    pub ino: u64,
}

/// Why `plan` does not include a path.
#[derive(Debug, thiserror::Error)]
pub enum PlanRefusal {
    #[error(transparent)]
    Protected(#[from] protected::Refusal),
    #[error("the path does not exist")]
    NotFound,
    #[error("cannot read the path: {0}")]
    Unreadable(io::Error),
    #[error("the path is given more than one time")]
    Duplicate,
    #[error("the path is inside {0:?}, which is also selected")]
    Inside(PathBuf),
    #[error("the folder contains a different volume at {0:?}")]
    ContainsVolume(PathBuf),
}

/// The result of [`plan`]. This is the Dry Run result.
#[derive(Debug)]
pub struct Plan {
    pub method: Method,
    /// The items to remove, in the order of the request.
    pub items: Vec<PlannedItem>,
    /// The paths of the request that are not items, with the reason.
    pub refused: Vec<(PathBuf, PlanRefusal)>,
    /// Paths inside the items that the cleaner could not read. Their sizes are not in the
    /// totals, and their removal can fail.
    pub issues: Vec<ScanIssue>,
    /// The number of files of all items (FR-32).
    pub files: u64,
    /// The space of all items (FR-32).
    pub bytes: u64,
    /// The plan was stopped with the cancel token. It is not complete, and `execute` refuses it.
    pub cancelled: bool,
}

/// Makes the plan for `request`. Reads the disk, never changes it (FR-34).
pub fn plan(request: &CleanRequest, options: &CleanerOptions, cancel: &CancelToken) -> Plan {
    let mut plan = Plan {
        method: request.method,
        items: Vec::new(),
        refused: Vec::new(),
        issues: Vec::new(),
        files: 0,
        bytes: 0,
        cancelled: false,
    };

    // 1. The protected check and `lstat` for each path. Remove duplicate paths.
    let mut found: Vec<(&PathBuf, PathBuf, fs::Metadata)> = Vec::new();
    let mut seen = HashSet::new();
    for path in &request.paths {
        let resolved = match options.protected.check(path) {
            Ok(p) => p,
            Err(r) => {
                plan.refused.push((path.clone(), r.into()));
                continue;
            }
        };
        let md = match fs::symlink_metadata(&resolved) {
            Ok(md) => md,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                plan.refused.push((path.clone(), PlanRefusal::NotFound));
                continue;
            }
            Err(e) => {
                plan.refused
                    .push((path.clone(), PlanRefusal::Unreadable(e)));
                continue;
            }
        };
        if !seen.insert((md.dev(), md.ino())) {
            plan.refused.push((path.clone(), PlanRefusal::Duplicate));
            continue;
        }
        found.push((path, resolved, md));
    }

    // 2. Refuse each path that is inside a different item. The comparison uses device and
    //    inode, so case and Unicode form do not matter.
    let mut kept = Vec::with_capacity(found.len());
    for (asked, path, md) in found {
        match ancestor_in(&path, &seen) {
            Some(upper) => plan
                .refused
                .push((asked.clone(), PlanRefusal::Inside(upper))),
            None => kept.push((asked, path, md)),
        }
    }

    // 3. Measure each item.
    for (asked, path, md) in kept {
        if cancel.is_cancelled() {
            plan.cancelled = true;
            break;
        }
        let kind = entry_kind(&md);
        let (files, bytes) = if kind == EntryKind::Dir {
            let options = ScanOptions {
                one_volume: true,
                ..ScanOptions::default()
            };
            let scan = match scanner::scan(&path, &options, cancel, None) {
                Ok(scan) => scan,
                Err(scanner::ScanError::Root { source, .. }) => {
                    plan.refused
                        .push((asked.clone(), PlanRefusal::Unreadable(source)));
                    continue;
                }
                Err(e) => {
                    plan.refused
                        .push((asked.clone(), PlanRefusal::Unreadable(io::Error::other(e))));
                    continue;
                }
            };
            if scan.cancelled {
                plan.cancelled = true;
                break;
            }
            if let Some(mount) = scan.skipped_volumes.into_iter().next() {
                plan.refused
                    .push((asked.clone(), PlanRefusal::ContainsVolume(mount)));
                continue;
            }
            plan.issues.extend(scan.issues);
            let files = scan.index.iter().filter(|(_, e)| !e.is_dir()).count() as u64;
            (files, scan.index.total_size())
        } else {
            (1, md.blocks().saturating_mul(512))
        };
        plan.files += files;
        plan.bytes = plan.bytes.saturating_add(bytes);
        plan.items.push(PlannedItem {
            path,
            kind,
            files,
            bytes,
            dev: md.dev(),
            ino: md.ino(),
        });
    }
    plan
}

/// The first parent folder of `path` whose device and inode are in `ids`.
fn ancestor_in(path: &Path, ids: &HashSet<(u64, u64)>) -> Option<PathBuf> {
    path.ancestors().skip(1).find_map(|p| {
        let md = fs::symlink_metadata(p).ok()?;
        ids.contains(&(md.dev(), md.ino())).then(|| p.to_path_buf())
    })
}

fn entry_kind(md: &fs::Metadata) -> EntryKind {
    let t = md.file_type();
    if t.is_dir() {
        EntryKind::Dir
    } else if t.is_file() {
        EntryKind::File
    } else if t.is_symlink() {
        EntryKind::Symlink
    } else {
        EntryKind::Other
    }
}
