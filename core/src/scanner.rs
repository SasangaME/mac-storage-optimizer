//! Walks a folder or volume and builds an [`Index`] (FR-1 to FR-8).
//!
//! # How a scan runs
//!
//! - A pool of worker threads reads directories at the same time (FR-6). A worker lists one
//!   directory and reads the metadata of each entry in it.
//! - The thread that calls [`scan`] owns the [`IndexBuilder`]. It takes each listing from the
//!   workers, adds the entries to the index, and sends the subdirectories back to the workers.
//!   A directory is added to the index before it is listed, so a parent always comes before
//!   its children, as the builder requires.
//! - The same thread counts hard links and APFS clones one time only (FR-4), sends progress
//!   events (FR-6), and checks the [`CancelToken`] (FR-7).
//!
//! # Sizes
//!
//! The size of an entry is the space that it uses on the disk (`st_blocks × 512`), not its
//! logical length (FR-3). Thus a sparse file shows only its allocated blocks.
//!
//! - **Hard links.** The first link that the scan finds gets the size. The other links get 0.
//! - **APFS clones.** On macOS, a file that can share blocks with a clone gets only its private
//!   size: the bytes that its removal would free. The first file found with a given clone ID
//!   also gets the shared bytes. Thus the data of a pure clone is counted one time.
//!   A clone that is changed after the copy gets a new clone ID, and the original keeps the
//!   old one. The bytes they still share are then counted one time for each file, so the
//!   total can be too high, never too low. On a real home folder this added nothing.
//!
//! # What the scan does not enter
//!
//! - Symbolic links. A link is added as an entry with its own small size (FR-5).
//! - Directories on a different volume from the root, if [`ScanOptions::one_volume`] is set
//!   (FR-5). The mount point is added as an entry. Its path is in [`Scan::skipped_volumes`].
//!
//! # Errors
//!
//! Only a root that cannot be read stops the scan ([`ScanError`]). Each other path that the
//! scan cannot read, or that disappears during the scan, goes into [`Scan::issues`], and the
//! scan continues (FR-8, NFR-8).

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, unbounded};

use crate::index::{EntryId, EntryKind, EntryMeta, Index, IndexBuilder, IndexError};

/// Settings for one scan.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// The number of worker threads. `0` uses the number of CPU cores.
    pub threads: usize,
    /// Do not enter directories on a different volume from the root (FR-5).
    pub one_volume: bool,
    /// The minimum time between two progress events.
    pub progress_interval: Duration,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            threads: 0,
            one_volume: true,
            progress_interval: Duration::from_millis(100),
        }
    }
}

/// Stops a scan from a different thread (FR-7).
///
/// Clones share the same flag. After [`cancel`](Self::cancel), [`scan`] returns soon with the
/// entries that it found so far and [`Scan::cancelled`] set.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// A progress event (FR-6). The scan sends one at most each
/// [`ScanOptions::progress_interval`], and one more at the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// Entries found that are not directories.
    pub files: u64,
    /// Directories found, the root included.
    pub dirs: u64,
    /// Bytes counted so far.
    pub bytes: u64,
    /// The directory that the scan read last.
    pub current: PathBuf,
}

/// A path that the scan could not read (FR-8).
#[derive(Debug)]
pub struct ScanIssue {
    pub path: PathBuf,
    pub error: io::Error,
}

/// The result of a scan.
#[derive(Debug)]
pub struct Scan {
    pub index: Index,
    /// Paths that the scan could not read, or that disappeared during the scan.
    pub issues: Vec<ScanIssue>,
    /// Mount points that the scan did not enter, because [`ScanOptions::one_volume`] is set.
    pub skipped_volumes: Vec<PathBuf>,
    /// The scan was stopped with a [`CancelToken`]. The index is not complete.
    pub cancelled: bool,
    pub elapsed: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("cannot read the scan root {path:?}: {source}")]
    Root { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Index(#[from] IndexError),
}

/// Scans `root` and returns the index of everything below it.
///
/// `root` can be a directory or a file. It is made absolute and its symbolic links are
/// resolved, because the user selected it. Below the root, the scan does not follow links.
///
/// Progress events go to `progress`, if given. The scan continues if the receiver is gone.
pub fn scan(
    root: &Path,
    options: &ScanOptions,
    cancel: &CancelToken,
    progress: Option<&Sender<Progress>>,
) -> Result<Scan, ScanError> {
    let started = Instant::now();
    let root_err = |source| ScanError::Root {
        path: root.to_path_buf(),
        source,
    };
    let root = fs::canonicalize(root).map_err(root_err)?;
    let root_md = fs::symlink_metadata(&root).map_err(root_err)?;
    let root_dev = root_md.dev();

    let mut state = State {
        builder: IndexBuilder::new(root.clone(), entry_meta(&root_md)),
        root_dev,
        one_volume: options.one_volume,
        hard_links: HashSet::new(),
        clones: HashSet::new(),
        issues: Vec::new(),
        skipped_volumes: Vec::new(),
        progress: Progress {
            files: 0,
            dirs: 0,
            bytes: alloc_size(&root_md),
            current: root.clone(),
        },
    };

    let mut cancelled = false;
    if root_md.is_dir() {
        state.progress.dirs = 1;
        cancelled = walk(&mut state, root, options, cancel, progress)?;
    } else {
        state.progress.files = 1;
    }

    if let Some(tx) = progress {
        let _ = tx.send(state.progress.clone());
    }
    Ok(Scan {
        index: state.builder.finish(),
        issues: state.issues,
        skipped_volumes: state.skipped_volumes,
        cancelled,
        elapsed: started.elapsed(),
    })
}

/// A directory for a worker to list.
struct Job {
    id: EntryId,
    path: PathBuf,
}

/// What a worker found in one directory.
struct Listing {
    id: EntryId,
    path: PathBuf,
    children: Vec<RawEntry>,
    issues: Vec<ScanIssue>,
}

struct RawEntry {
    name: OsString,
    meta: EntryMeta,
    dev: u64,
    ino: u64,
    nlink: u64,
    clone: Option<CloneInfo>,
}

/// Clone data for a file that can share blocks with other files.
#[derive(Debug, Clone, Copy)]
struct CloneInfo {
    id: u64,
    private_size: u64,
}

/// Data that only the coordinating thread changes.
struct State {
    builder: IndexBuilder,
    root_dev: u64,
    one_volume: bool,
    /// `(dev, inode)` of each file with more than one link that is already counted.
    hard_links: HashSet<(u64, u64)>,
    /// `(dev, clone ID)` of each clone family whose shared bytes are already counted.
    clones: HashSet<(u64, u64)>,
    issues: Vec<ScanIssue>,
    skipped_volumes: Vec<PathBuf>,
    progress: Progress,
}

/// Runs the worker pool from the root directory. Returns `true` if the scan was cancelled.
fn walk(
    state: &mut State,
    root: PathBuf,
    options: &ScanOptions,
    cancel: &CancelToken,
    progress: Option<&Sender<Progress>>,
) -> Result<bool, ScanError> {
    let threads = match options.threads {
        0 => thread::available_parallelism().map_or(4, |n| n.get()),
        n => n,
    };
    let (job_tx, job_rx) = unbounded::<Job>();
    let (result_tx, result_rx) = unbounded::<Listing>();

    // Stops the workers after a cancel or an error. A separate token, so that an error does
    // not change the token of the caller.
    let stop = CancelToken::new();

    thread::scope(|s| {
        for _ in 0..threads {
            let jobs = job_rx.clone();
            let results = result_tx.clone();
            let (cancel, stop) = (cancel.clone(), stop.clone());
            s.spawn(move || worker(&jobs, &results, &cancel, &stop));
        }
        // The workers hold the only senders of results, and the only receivers of jobs.
        drop(result_tx);
        drop(job_rx);

        let mut pending = 1usize;
        let mut last_event = Instant::now();
        let _ = job_tx.send(Job {
            id: state.builder.root(),
            path: root,
        });

        let outcome = loop {
            if cancel.is_cancelled() {
                break Ok(true);
            }
            if pending == 0 {
                break Ok(false);
            }
            match result_rx.recv_timeout(options.progress_interval) {
                Ok(listing) => {
                    pending -= 1;
                    match state.add_listing(listing) {
                        Ok(subdirs) => {
                            for job in subdirs {
                                pending += 1;
                                let _ = job_tx.send(job);
                            }
                        }
                        Err(e) => break Err(e),
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                // All workers are gone. This does not occur while `job_tx` is alive.
                Err(RecvTimeoutError::Disconnected) => break Ok(false),
            }
            if let Some(tx) = progress
                && last_event.elapsed() >= options.progress_interval
            {
                let _ = tx.send(state.progress.clone());
                last_event = Instant::now();
            }
        };

        // Let the workers stop. They drop the jobs that are left without reading them.
        stop.cancel();
        drop(job_tx);
        drop(result_rx);
        outcome
    })
}

fn worker(
    jobs: &Receiver<Job>,
    results: &crossbeam_channel::Sender<Listing>,
    cancel: &CancelToken,
    stop: &CancelToken,
) {
    let stopped = || cancel.is_cancelled() || stop.is_cancelled();
    for job in jobs {
        if stopped() {
            continue;
        }
        let listing = list_dir(job, &stopped);
        if results.send(listing).is_err() {
            return;
        }
    }
}

/// Reads one directory. Never fails: each error becomes an issue in the listing.
fn list_dir(job: Job, stopped: &dyn Fn() -> bool) -> Listing {
    let mut listing = Listing {
        id: job.id,
        path: job.path,
        children: Vec::new(),
        issues: Vec::new(),
    };
    let dir = match fs::read_dir(&listing.path) {
        Ok(dir) => dir,
        Err(error) => {
            listing.issues.push(ScanIssue {
                path: listing.path.clone(),
                error,
            });
            return listing;
        }
    };

    for item in dir {
        if stopped() {
            break;
        }
        let item = match item {
            Ok(item) => item,
            Err(error) => {
                listing.issues.push(ScanIssue {
                    path: listing.path.clone(),
                    error,
                });
                continue;
            }
        };
        // `DirEntry::metadata` does not follow symbolic links.
        let md = match item.metadata() {
            Ok(md) => md,
            Err(error) => {
                listing.issues.push(ScanIssue {
                    path: item.path(),
                    error,
                });
                continue;
            }
        };
        let meta = entry_meta(&md);
        let clone = if meta.kind == EntryKind::File && meta.alloc_size > 0 {
            clone_info(&item.path())
        } else {
            None
        };
        listing.children.push(RawEntry {
            name: item.file_name(),
            meta,
            dev: md.dev(),
            ino: md.ino(),
            nlink: md.nlink(),
            clone,
        });
    }
    listing
}

impl State {
    /// Adds the entries of one listing to the index. Returns the subdirectories to list next.
    fn add_listing(&mut self, listing: Listing) -> Result<Vec<Job>, ScanError> {
        self.issues.extend(listing.issues);
        let mut subdirs = Vec::new();

        for child in listing.children {
            let mut meta = child.meta;
            meta.alloc_size = self.counted_size(&child);
            let id = match self.builder.push(listing.id, &child.name, meta) {
                Ok(id) => id,
                // The OS never gives such a name. Record it and go on.
                Err(IndexError::InvalidName(_)) => {
                    self.issues.push(ScanIssue {
                        path: listing.path.join(&child.name),
                        error: io::Error::new(io::ErrorKind::InvalidData, "invalid file name"),
                    });
                    continue;
                }
                Err(e) => return Err(e.into()),
            };

            self.progress.bytes += meta.alloc_size;
            if meta.kind == EntryKind::Dir {
                self.progress.dirs += 1;
                let path = listing.path.join(&child.name);
                if self.one_volume && child.dev != self.root_dev {
                    self.skipped_volumes.push(path);
                } else {
                    subdirs.push(Job { id, path });
                }
            } else {
                self.progress.files += 1;
            }
        }

        self.progress.current = listing.path;
        Ok(subdirs)
    }

    /// The size to count for an entry, after hard links and clones (FR-4).
    fn counted_size(&mut self, e: &RawEntry) -> u64 {
        if e.meta.kind != EntryKind::File {
            return e.meta.alloc_size;
        }
        if e.nlink > 1 && !self.hard_links.insert((e.dev, e.ino)) {
            return 0;
        }
        match e.clone {
            Some(c) if self.clones.insert((e.dev, c.id)) => e.meta.alloc_size,
            Some(c) => c.private_size.min(e.meta.alloc_size),
            None => e.meta.alloc_size,
        }
    }
}

fn entry_meta(md: &Metadata) -> EntryMeta {
    let ft = md.file_type();
    let kind = if ft.is_dir() {
        EntryKind::Dir
    } else if ft.is_file() {
        EntryKind::File
    } else if ft.is_symlink() {
        EntryKind::Symlink
    } else {
        EntryKind::Other
    };
    EntryMeta {
        kind,
        alloc_size: alloc_size(md),
        mtime: md.mtime(),
        atime: md.atime(),
    }
}

/// Bytes allocated on disk. `st_blocks` is in 512-byte units on macOS and Linux.
fn alloc_size(md: &Metadata) -> u64 {
    md.blocks().saturating_mul(512)
}

/// Reads the APFS clone data of a regular file. `None` if the file shares no blocks, or if
/// the volume does not give the data.
#[cfg(target_os = "macos")]
fn clone_info(path: &Path) -> Option<CloneInfo> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    // From <sys/attr.h> and <sys/stat.h>. The `libc` crate does not have them.
    const ATTR_BIT_MAP_COUNT: u16 = 5;
    const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
    const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x0000_0008;
    const ATTR_CMNEXT_CLONEID: u32 = 0x0000_0100;
    const ATTR_CMNEXT_EXT_FLAGS: u32 = 0x0000_0200;
    const FSOPT_NOFOLLOW: u32 = 0x0000_0001;
    const FSOPT_PACK_INVAL_ATTRS: u32 = 0x0000_0008;
    const FSOPT_ATTR_CMN_EXTENDED: u32 = 0x0000_0020;
    const EF_MAY_SHARE_BLOCKS: u64 = 0x0000_0001;
    const WANTED: u32 = ATTR_CMNEXT_PRIVATESIZE | ATTR_CMNEXT_CLONEID | ATTR_CMNEXT_EXT_FLAGS;

    #[repr(C)]
    struct AttrList {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    let mut request = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: WANTED,
    };
    // Layout of the reply: u32 length, attribute_set_t (5 × u32) of the returned
    // attributes, then the private size (off_t), the clone ID (u64), and the extended
    // flags (u64), in the order of their bits. Values are only 4-byte aligned.
    let mut buf = [0u8; 64];
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `request` and `buf` are valid for the call, and the kernel writes at most
    // `buf.len()` bytes into `buf`.
    let rc = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&raw mut request).cast(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            FSOPT_NOFOLLOW | FSOPT_PACK_INVAL_ATTRS | FSOPT_ATTR_CMN_EXTENDED,
        )
    };
    if rc != 0 {
        return None;
    }

    let u32_at = |at: usize| u32::from_ne_bytes(buf[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_ne_bytes(buf[at..at + 8].try_into().unwrap());
    let returned_fork = u32_at(4 + 4 * 4);
    if returned_fork & WANTED != WANTED {
        return None;
    }
    let private_size = i64::from_ne_bytes(buf[24..32].try_into().unwrap());
    let clone_id = u64_at(32);
    let ext_flags = u64_at(40);
    (ext_flags & EF_MAY_SHARE_BLOCKS != 0).then_some(CloneInfo {
        id: clone_id,
        private_size: u64::try_from(private_size).unwrap_or(0),
    })
}

#[cfg(not(target_os = "macos"))]
fn clone_info(_path: &Path) -> Option<CloneInfo> {
    None
}
