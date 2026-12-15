//! The cleaner: the only module that removes files (FR-30 to FR-36).
//!
//! A removal has two steps:
//!
//! 1. [`plan`] reads the disk and never changes it. Its result is the Dry Run (FR-34): the
//!    items that the cleaner will remove, the paths that it refuses with the reason, and the
//!    number of files and bytes that the user confirms (FR-32).
//! 2. [`execute`] removes the items of a confirmed plan.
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
//!
//! # What `execute` does
//!
//! Before it changes anything, `execute` refuses the full request if:
//!
//! - the plan was cancelled, so it is not complete;
//! - the confirmation does not agree with the number of files and bytes of the plan (FR-32);
//! - the method is [`Method::Permanent`], and permanent removal is not turned on in the
//!   settings, or the caller gives no [`PermanentConfirmation`] (FR-31). The second
//!   confirmation is always necessary for a permanent removal;
//! - the removal log cannot be opened (FR-35).
//!
//! Then, for each item in sequence:
//!
//! 1. It stops if the cancel token is set. The items that are removed stay removed.
//! 2. It does the protected check again (FR-33, NFR-9). The [`Plan`] is a public struct, so the
//!    cleaner does not trust it.
//! 3. It reads the item again with `lstat`. If the device, the inode, or the kind is different
//!    from the plan, it does not remove the item. Thus a file that is changed into a symbolic
//!    link after the plan is not removed.
//! 4. It moves the item to the Trash (FR-30), or removes it permanently (FR-31).
//! 5. It writes one line to the removal log (FR-35). If the log cannot be written, it stops.
//!
//! An item that fails does not stop the other items. The report gives each item that is not
//! removed, with the reason (FR-36).
//!
//! # Empty the Trash (FR-18)
//!
//! [`empty_trash_plan`] makes a plan with each child of the Trash folder (`~/.Trash`) as an
//! item, and [`Method::Permanent`]. The Trash folder itself stays (it is protected).
//! The user asks for it directly, as in Finder, so it does not need the permanent-removal
//! setting. It always needs the second confirmation ([`PermanentConfirmation`]).
//!
//! Because [`Plan`] is a public struct, `execute` does not trust [`Plan::empty_trash`]: in such
//! a plan it removes only the direct children of [`CleanerOptions::trash_folder`].
//!
//! Without Full Disk Access, macOS does not let the app read `~/.Trash`. The plan is then empty,
//! and the Trash folder is in [`Plan::refused`] with the error. M3 empties only the Trash of the
//! home folder, not the `.Trashes` folders on other volumes.
//!
//! # Permanent removal
//!
//! A file, a symbolic link, or another entry is removed with `unlink`: a symbolic link is
//! removed, not its target. A folder is removed with [`fs::remove_dir_all`], which does not
//! follow symbolic links inside the folder. If it stops at an error, the folder is partly
//! removed: the report gives the error and the space that is still used.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{SystemTime, UNIX_EPOCH};

pub mod log;
pub mod trash;

use self::log::{LogRecord, LogResult, RemovalLog};
use self::trash::Trash;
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
    /// The Trash folder that [`empty_trash_plan`] empties. Default `~/.Trash`.
    pub trash_folder: PathBuf,
}

impl CleanerOptions {
    /// The defaults for `home`: the built-in protected paths, the log in
    /// `~/Library/Application Support/MacStorageOptimizer/removals.jsonl`, no permanent
    /// removal, and the Trash folder `~/.Trash`. Tests give a temporary folder as `home`.
    pub fn for_home(home: &Path) -> Self {
        Self {
            protected: ProtectedPaths::for_home(home),
            log_path: home.join("Library/Application Support/MacStorageOptimizer/removals.jsonl"),
            allow_permanent: false,
            trash_folder: home.join(".Trash"),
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
    /// The plan empties the Trash ([`empty_trash_plan`]). It does not need the
    /// permanent-removal setting, and `execute` removes only children of the Trash folder.
    pub empty_trash: bool,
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
        empty_trash: false,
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

/// Makes the plan to empty the Trash (FR-18): each child of [`CleanerOptions::trash_folder`],
/// removed permanently. Reads the disk, never changes it.
pub fn empty_trash_plan(options: &CleanerOptions, cancel: &CancelToken) -> Plan {
    let folder = &options.trash_folder;
    let (paths, refusal) = match fs::read_dir(folder) {
        Ok(entries) => {
            let mut paths = Vec::new();
            let mut error = None;
            for entry in entries {
                match entry {
                    Ok(e) => paths.push(e.path()),
                    Err(e) => error = Some(e),
                }
            }
            (paths, error)
        }
        // No Trash folder: nothing to empty.
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Vec::new(), None),
        // Usually: no Full Disk Access.
        Err(e) => (Vec::new(), Some(e)),
    };
    let request = CleanRequest {
        paths,
        method: Method::Permanent,
    };
    let mut result = plan(&request, options, cancel);
    if let Some(e) = refusal {
        result
            .refused
            .push((folder.clone(), PlanRefusal::Unreadable(e)));
    }
    result.empty_trash = true;
    result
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

/// The numbers that the user confirmed (FR-32). The front end makes it from the numbers that
/// it showed to the user, and [`execute`] compares them with the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmation {
    pub files: u64,
    pub bytes: u64,
}

/// The second confirmation of a permanent removal (FR-31). The front end asks the user a
/// second time, then makes it with [`Plan::confirm_permanent`]. It is necessary for each
/// permanent removal, and no setting can turn it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermanentConfirmation {
    files: u64,
    bytes: u64,
}

impl Plan {
    /// The second confirmation for this plan. Call it only after the user confirmed the
    /// permanent removal a second time.
    pub fn confirm_permanent(&self) -> PermanentConfirmation {
        PermanentConfirmation {
            files: self.files,
            bytes: self.bytes,
        }
    }
}

/// Why [`execute`] did not start. Nothing on the disk is changed.
#[derive(Debug, thiserror::Error)]
pub enum CleanError {
    #[error("the plan was cancelled and is not complete")]
    IncompletePlan,
    #[error(
        "the confirmation ({given_files} files, {given_bytes} bytes) does not agree with the \
         plan ({files} files, {bytes} bytes)"
    )]
    Mismatch {
        files: u64,
        bytes: u64,
        given_files: u64,
        given_bytes: u64,
    },
    #[error("permanent removal is not turned on in the settings")]
    PermanentNotAllowed,
    #[error("permanent removal needs a second confirmation")]
    NoSecondConfirmation,
    #[error("the second confirmation is for a different plan")]
    WrongSecondConfirmation,
    #[error("cannot open the removal log: {0}")]
    Log(io::Error),
}

/// Why one item was not removed.
#[derive(Debug, thiserror::Error)]
pub enum CleanIssue {
    #[error(transparent)]
    Protected(protected::Refusal),
    #[error("the item no longer exists")]
    NotFound,
    #[error("the item changed after the plan")]
    ChangedSincePlan,
    #[error("cannot move the item to the Trash: {0}")]
    Trash(io::Error),
    #[error("cannot remove the item: {0}")]
    Remove(io::Error),
    #[error("the folder is partly removed ({bytes_left} bytes are left): {error}")]
    PartlyRemoved { error: io::Error, bytes_left: u64 },
    #[error("cannot read the item: {0}")]
    Unreadable(io::Error),
    #[error("not removed: the item is not in the Trash folder")]
    NotInTrash,
    #[error("not removed: the removal was stopped")]
    Cancelled,
    #[error("not removed: the removal log cannot be written")]
    LogFailed,
}

/// One item that [`execute`] removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedItem {
    pub path: PathBuf,
    /// The new path of the item in the Trash. `None` for a permanent removal.
    pub trash_path: Option<PathBuf>,
    pub files: u64,
    pub bytes: u64,
}

/// A progress event of [`execute`]. One is sent before each item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanProgress {
    /// The items that are complete (removed or failed).
    pub done: usize,
    pub total: usize,
    pub current: PathBuf,
}

/// The result of [`execute`] (FR-36).
#[derive(Debug)]
pub struct CleanReport {
    pub removed: Vec<RemovedItem>,
    /// Each item that is not removed, with the reason.
    pub failed: Vec<(PathBuf, CleanIssue)>,
    /// The space that the user got back now, from permanent removals, partly removed folders
    /// included. 0 for the Trash: the space comes back when the user empties the Trash.
    pub bytes_freed: u64,
    /// The space of the items that are now in the Trash.
    pub bytes_in_trash: u64,
    /// The removal was stopped with the cancel token.
    pub cancelled: bool,
    /// The removal log could not be written after an item was removed, so the cleaner stopped.
    pub log_error: Option<io::Error>,
}

/// Removes the items of `plan` (FR-30 to FR-36). Refer to the module documentation for the
/// steps.
pub fn execute(
    plan: &Plan,
    confirm: Confirmation,
    permanent: Option<PermanentConfirmation>,
    options: &CleanerOptions,
    trash: &dyn Trash,
    cancel: &CancelToken,
    progress: Option<&Sender<CleanProgress>>,
) -> Result<CleanReport, CleanError> {
    if plan.cancelled {
        return Err(CleanError::IncompletePlan);
    }
    if confirm.files != plan.files || confirm.bytes != plan.bytes {
        return Err(CleanError::Mismatch {
            files: plan.files,
            bytes: plan.bytes,
            given_files: confirm.files,
            given_bytes: confirm.bytes,
        });
    }
    if plan.method == Method::Permanent {
        if !options.allow_permanent && !plan.empty_trash {
            return Err(CleanError::PermanentNotAllowed);
        }
        match permanent {
            None => return Err(CleanError::NoSecondConfirmation),
            Some(p) if p != plan.confirm_permanent() => {
                return Err(CleanError::WrongSecondConfirmation);
            }
            Some(_) => {}
        }
    }
    let mut log = RemovalLog::open(&options.log_path).map_err(CleanError::Log)?;

    let mut report = CleanReport {
        removed: Vec::new(),
        failed: Vec::new(),
        bytes_freed: 0,
        bytes_in_trash: 0,
        cancelled: false,
        log_error: None,
    };
    let total = plan.items.len();
    for (done, item) in plan.items.iter().enumerate() {
        if report.log_error.is_some() {
            report
                .failed
                .push((item.path.clone(), CleanIssue::LogFailed));
            continue;
        }
        if report.cancelled || cancel.is_cancelled() {
            report.cancelled = true;
            report
                .failed
                .push((item.path.clone(), CleanIssue::Cancelled));
            continue;
        }
        if let Some(tx) = progress {
            let _ = tx.send(CleanProgress {
                done,
                total,
                current: item.path.clone(),
            });
        }

        let result = check_item(item, options)
            .and_then(|()| {
                if plan.empty_trash {
                    check_in_trash(item, options)
                } else {
                    Ok(())
                }
            })
            .and_then(|()| match plan.method {
                Method::Trash => trash
                    .move_to_trash(&item.path)
                    .map(Some)
                    .map_err(CleanIssue::Trash),
                Method::Permanent => remove_permanently(item).map(|()| None),
            });
        let log_result = match &result {
            Ok(trash_path) => LogResult::Removed {
                trash_path: trash_path.clone(),
            },
            Err(issue) => LogResult::Failed {
                error: issue.to_string(),
            },
        };
        let record = LogRecord {
            time: now(),
            method: plan.method,
            path: item.path.clone(),
            files: item.files,
            bytes: item.bytes,
            result: log_result,
        };
        if let Err(e) = log.append(&record) {
            report.log_error = Some(e);
        }
        match result {
            Ok(trash_path) => {
                match trash_path {
                    Some(_) => {
                        report.bytes_in_trash = report.bytes_in_trash.saturating_add(item.bytes);
                    }
                    None => report.bytes_freed = report.bytes_freed.saturating_add(item.bytes),
                }
                report.removed.push(RemovedItem {
                    path: item.path.clone(),
                    trash_path,
                    files: item.files,
                    bytes: item.bytes,
                });
            }
            Err(issue) => {
                if let CleanIssue::PartlyRemoved { bytes_left, .. } = issue {
                    let freed = item.bytes.saturating_sub(bytes_left);
                    report.bytes_freed = report.bytes_freed.saturating_add(freed);
                }
                report.failed.push((item.path.clone(), issue));
            }
        }
    }
    Ok(report)
}

/// Steps 2 and 3 of `execute` for one item: the protected check, and the same file as in the
/// plan.
fn check_item(item: &PlannedItem, options: &CleanerOptions) -> Result<(), CleanIssue> {
    match options.protected.check(&item.path) {
        Ok(resolved) if resolved == item.path => {}
        // The parent folder now resolves to a different place.
        Ok(_) => return Err(CleanIssue::ChangedSincePlan),
        Err(r) => return Err(CleanIssue::Protected(r)),
    }
    let md = match fs::symlink_metadata(&item.path) {
        Ok(md) => md,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(CleanIssue::NotFound),
        Err(e) => return Err(CleanIssue::Unreadable(e)),
    };
    if md.dev() != item.dev || md.ino() != item.ino || entry_kind(&md) != item.kind {
        return Err(CleanIssue::ChangedSincePlan);
    }
    Ok(())
}

/// For a plan that empties the Trash: the item must be a direct child of the Trash folder.
fn check_in_trash(item: &PlannedItem, options: &CleanerOptions) -> Result<(), CleanIssue> {
    let trash = fs::canonicalize(&options.trash_folder).map_err(CleanIssue::Unreadable)?;
    if item.path.parent() == Some(trash.as_path()) {
        Ok(())
    } else {
        Err(CleanIssue::NotInTrash)
    }
}

/// Removes one item permanently. The caller did [`check_item`] just before.
fn remove_permanently(item: &PlannedItem) -> Result<(), CleanIssue> {
    if item.kind != EntryKind::Dir {
        return fs::remove_file(&item.path).map_err(CleanIssue::Remove);
    }
    match fs::remove_dir_all(&item.path) {
        Ok(()) => Ok(()),
        Err(error) => match fs::symlink_metadata(&item.path) {
            // Nothing is left: a different program removed the rest.
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err(CleanIssue::PartlyRemoved {
                error,
                bytes_left: bytes_left(&item.path),
            }),
        },
    }
}

/// The space that is still used below `path`, after a folder was partly removed.
fn bytes_left(path: &Path) -> u64 {
    let options = ScanOptions {
        one_volume: true,
        ..ScanOptions::default()
    };
    scanner::scan(path, &options, &CancelToken::new(), None)
        .map_or(0, |scan| scan.index.total_size())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
