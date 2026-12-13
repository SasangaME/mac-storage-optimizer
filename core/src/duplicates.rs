//! Finds files that have the same contents (FR-12).
//!
//! The duplicate finder reads the contents of files, so it is slow. It is a separate step
//! after the scan, with its own [`CancelToken`], progress events, and list of issues.
//!
//! # Steps
//!
//! 1. **Candidates.** Regular files of the index with a size of
//!    [`DuplicateOptions::min_size`] or more. The size in the index is the space that the
//!    removal of the file frees. It is 0 for a second hard link and for a pure APFS clone, so
//!    these are never candidates: their removal frees nothing.
//! 2. **Length.** The finder reads the metadata of each candidate again (`lstat`) and groups
//!    the files by logical length. It drops each group of one file.
//! 3. **Partial hash.** A BLAKE3 hash of the first 16 KiB and the last 16 KiB of each file.
//! 4. **Full hash.** A BLAKE3 hash of all of the file, read in blocks of 1 MiB.
//!
//! After each step, groups of one file are dropped. A BLAKE3 collision is not a practical
//! risk, so the finder does not compare the bytes again.
//!
//! # Files that the finder does not examine
//!
//! The finder skips files where the removal of one copy can damage data or an app:
//!
//! - files below a path of [`DuplicateOptions::skip`] (by default `~/.Trash`, `~/Library`, and the Go
//!   module cache `~/go/pkg/mod`);
//! - hidden files, and files below a hidden folder (for example `.git`);
//! - files below a `node_modules` folder;
//! - files inside a package bundle, for example an app or a Photos library.
//!
//! # Changes and errors
//!
//! A file that the finder cannot read goes into [`Duplicates::issues`]. A file that changed
//! after the scan, or that changes while the finder reads it, also goes into the issues and
//! out of its group (NFR-8).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::hash::Hash;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{RecvTimeoutError, unbounded};

use crate::classifier::has_extension;
use crate::index::{EntryId, EntryKind, Index};
use crate::scanner::{CancelToken, ScanIssue};

/// Default for [`DuplicateOptions::min_size`]: 1 MB.
pub const DEFAULT_MIN_SIZE: u64 = 1_000_000;

/// The bytes that the partial hash reads at the start and at the end of a file.
const PARTIAL: u64 = 16 * 1024;
/// The block size of the full hash.
const BLOCK: usize = 1024 * 1024;

/// Extensions of package bundles. Finder shows each one as one file, but it is a folder.
const BUNDLES: &[&str] = &[
    "app",
    "bundle",
    "framework",
    "plugin",
    "kext",
    "photoslibrary",
    "photolibrary",
    "aplibrary",
    "musiclibrary",
    "tvlibrary",
    "fcpbundle",
    "logicx",
    "band",
    "xcarchive",
    "imovielibrary",
];

/// Settings for [`find_duplicates`].
#[derive(Debug, Clone)]
pub struct DuplicateOptions {
    /// Files with a size in the index smaller than this are not examined. A value of 0 is
    /// the same as 1: files that use no space are never duplicates.
    pub min_size: u64,
    /// Files below these paths are not examined. Give canonical paths, as for
    /// [`Index::find`].
    pub skip: Vec<PathBuf>,
    /// The number of worker threads that read files. `0` uses the number of CPU cores, at
    /// most 8.
    pub threads: usize,
    /// The minimum time between two progress events.
    pub progress_interval: Duration,
}

/// The folders below the home folder that the finder skips by default.
const SKIP_BELOW_HOME: [&str; 3] = [".Trash", "Library", "go/pkg/mod"];

impl DuplicateOptions {
    /// The default options, with `skip` set to `~/.Trash`, `~/Library`, and `~/go/pkg/mod`
    /// below `home`. Give a canonical `home`.
    pub fn for_home(home: &Path) -> Self {
        Self {
            min_size: DEFAULT_MIN_SIZE,
            skip: SKIP_BELOW_HOME.map(|rel| home.join(rel)).to_vec(),
            threads: 0,
            progress_interval: Duration::from_millis(100),
        }
    }
}

impl Default for DuplicateOptions {
    /// [`for_home`](Self::for_home) with the home folder of the user. If the home folder is
    /// not known, `skip` is empty.
    fn default() -> Self {
        match std::env::home_dir() {
            Some(home) => Self::for_home(&home),
            None => Self {
                skip: Vec::new(),
                ..Self::for_home(Path::new("/"))
            },
        }
    }
}

/// The step that the finder does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Reads the metadata of the candidates.
    Length,
    /// Reads the start and the end of each file.
    Partial,
    /// Reads all of each file.
    Full,
}

/// A progress event. The finder sends one at most each
/// [`DuplicateOptions::progress_interval`], and one at the end of each stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateProgress {
    pub stage: Stage,
    /// Files complete in this stage.
    pub files_done: u64,
    /// Files to examine in this stage.
    pub files_total: u64,
    /// Bytes read in this stage.
    pub bytes_done: u64,
    /// Bytes to read in this stage.
    pub bytes_total: u64,
}

/// Files with the same contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    /// The logical length of each file, in bytes.
    pub len: u64,
    /// Two or more files. The first file is the one to keep by default: the file with the
    /// oldest date of last change (then the smallest ID).
    pub files: Vec<EntryId>,
    /// The space that the removal of all files except the first frees: the sum of their sizes
    /// in the index.
    pub reclaimable: u64,
}

/// The result of [`find_duplicates`].
#[derive(Debug)]
pub struct Duplicates {
    /// The groups, the largest [`reclaimable`](DuplicateGroup::reclaimable) first.
    pub groups: Vec<DuplicateGroup>,
    /// Files that the finder could not read, or that changed.
    pub issues: Vec<ScanIssue>,
    /// The finder was stopped with the [`CancelToken`]. The groups are empty.
    pub cancelled: bool,
    pub elapsed: Duration,
}

/// One file that the finder examines.
#[derive(Debug)]
struct Candidate {
    id: EntryId,
    path: PathBuf,
    len: u64,
    /// The identity and state of the file at the `lstat` of stage 2. A file that does not
    /// agree with it later has changed.
    stamp: Stamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
}

impl Stamp {
    fn of(md: &fs::Metadata) -> Self {
        Self {
            dev: md.dev(),
            ino: md.ino(),
            len: md.len(),
            mtime: md.mtime(),
            mtime_nsec: md.mtime_nsec(),
        }
    }
}

fn changed(path: PathBuf) -> ScanIssue {
    ScanIssue {
        path,
        error: io::Error::other("the file changed after the scan"),
    }
}

/// Finds the groups of files in `index` that have the same contents.
///
/// Progress events go to `progress`, if given. The finder continues if the receiver is gone.
pub fn find_duplicates(
    index: &Index,
    options: &DuplicateOptions,
    cancel: &CancelToken,
    progress: Option<&Sender<DuplicateProgress>>,
) -> Duplicates {
    let started = Instant::now();
    let mut finder = Finder {
        options,
        cancel,
        progress,
        issues: Vec::new(),
    };
    let groups = finder.run(index);
    let cancelled = cancel.is_cancelled();
    Duplicates {
        groups: if cancelled { Vec::new() } else { groups },
        issues: finder.issues,
        cancelled,
        elapsed: started.elapsed(),
    }
}

struct Finder<'a> {
    options: &'a DuplicateOptions,
    cancel: &'a CancelToken,
    progress: Option<&'a Sender<DuplicateProgress>>,
    issues: Vec<ScanIssue>,
}

impl Finder<'_> {
    fn run(&mut self, index: &Index) -> Vec<DuplicateGroup> {
        // Stages 1 and 2.
        let candidates = self.candidates(index);
        let groups = split(candidates.iter().enumerate().map(|(i, c)| (c.len, i)));
        let groups = dedupe_inodes(groups, &candidates);

        // Stage 3. `key[i]` is the last hash of candidate `i`, or `None` if it failed.
        let mut key: Vec<Option<[u8; 32]>> = vec![None; candidates.len()];
        let jobs: Vec<usize> = groups.into_iter().flatten().collect();
        let partial = self.hash_all(&candidates, &jobs, Stage::Partial);
        for (&i, hash) in jobs.iter().zip(partial) {
            key[i] = hash;
        }
        let groups = split(
            jobs.iter()
                .filter_map(|&i| Some(((candidates[i].len, key[i]?), i))),
        );

        // Stage 4. A file of at most two partial blocks was read in full in stage 3, so its
        // partial hash is its full hash.
        let (small, large): (Vec<usize>, Vec<usize>) = groups
            .into_iter()
            .flatten()
            .partition(|&i| candidates[i].len <= 2 * PARTIAL);
        let full = self.hash_all(&candidates, &large, Stage::Full);
        for (&i, hash) in large.iter().zip(full) {
            key[i] = hash;
        }
        let groups = split(
            small
                .iter()
                .chain(&large)
                .filter_map(|&i| Some(((candidates[i].len, key[i]?), i))),
        );

        let mut groups: Vec<DuplicateGroup> = groups
            .into_iter()
            .map(|g| group(index, &candidates, g))
            .collect();
        groups.sort_by(|a, b| {
            b.reclaimable
                .cmp(&a.reclaimable)
                .then(a.files[0].cmp(&b.files[0]))
        });
        groups
    }

    /// Stages 1 and 2: the files that the finder examines, with their metadata.
    fn candidates(&mut self, index: &Index) -> Vec<Candidate> {
        let min_size = self.options.min_size.max(1);
        let skip: Vec<EntryId> = self
            .options
            .skip
            .iter()
            .filter_map(|p| index.find(p))
            .collect();

        let ids: Vec<EntryId> = index
            .iter()
            .filter(|(_, e)| e.kind() == EntryKind::File && e.size() >= min_size)
            .map(|(id, _)| id)
            .filter(|&id| !is_skipped(index, id, &skip))
            .collect();

        let total = ids.len() as u64;
        let mut ticker = Ticker::new(self.options.progress_interval);
        let mut out = Vec::with_capacity(ids.len());
        for (n, id) in ids.into_iter().enumerate() {
            if self.cancel.is_cancelled() {
                return Vec::new();
            }
            if ticker.due() {
                self.send(Stage::Length, n as u64, total, 0, 0);
            }
            let Some(path) = index.path(id) else { continue };
            let md = match fs::symlink_metadata(&path) {
                Ok(md) => md,
                Err(error) => {
                    self.issues.push(ScanIssue { path, error });
                    continue;
                }
            };
            let entry = index.get(id).expect("the ID comes from the index");
            if !md.file_type().is_file() || md.mtime() != entry.mtime() {
                self.issues.push(changed(path));
                continue;
            }
            out.push(Candidate {
                id,
                path,
                len: md.len(),
                stamp: Stamp::of(&md),
            });
        }
        self.send(Stage::Length, total, total, 0, 0);
        out
    }

    /// Hashes the candidates `jobs` on the worker threads. The result has one value for each
    /// job, in the same order: `None` for a file that the finder could not read, or if the
    /// finder was cancelled.
    fn hash_all(
        &mut self,
        candidates: &[Candidate],
        jobs: &[usize],
        stage: Stage,
    ) -> Vec<Option<[u8; 32]>> {
        let mut hashes = vec![None; jobs.len()];
        if jobs.is_empty() || self.cancel.is_cancelled() {
            return hashes;
        }
        let read_len = |c: &Candidate| match stage {
            Stage::Partial => c.len.min(2 * PARTIAL),
            _ => c.len,
        };
        let files_total = jobs.len() as u64;
        let bytes_total: u64 = jobs.iter().map(|&i| read_len(&candidates[i])).sum();

        let threads = match self.options.threads {
            0 => thread::available_parallelism().map_or(4, |n| n.get().min(8)),
            n => n,
        }
        .min(jobs.len());
        let next = AtomicUsize::new(0);
        let bytes_done = AtomicU64::new(0);
        let cancel = self.cancel;

        thread::scope(|s| {
            let (tx, rx) = unbounded::<(usize, io::Result<[u8; 32]>)>();
            for _ in 0..threads {
                let tx = tx.clone();
                let (next, bytes_done) = (&next, &bytes_done);
                s.spawn(move || {
                    loop {
                        let k = next.fetch_add(1, Ordering::Relaxed);
                        if k >= jobs.len() || cancel.is_cancelled() {
                            break;
                        }
                        let c = &candidates[jobs[k]];
                        let result = hash_file(c, stage, cancel, bytes_done);
                        if tx.send((k, result)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);

            let mut ticker = Ticker::new(self.options.progress_interval);
            let mut files_done = 0u64;
            loop {
                match rx.recv_timeout(self.options.progress_interval) {
                    Ok((k, result)) => {
                        files_done += 1;
                        match result {
                            Ok(hash) => hashes[k] = Some(hash),
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                            Err(error) => self.issues.push(ScanIssue {
                                path: candidates[jobs[k]].path.clone(),
                                error,
                            }),
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if ticker.due() {
                    let bytes = bytes_done.load(Ordering::Relaxed);
                    self.send(stage, files_done, files_total, bytes, bytes_total);
                }
            }
            if !cancel.is_cancelled() {
                self.send(stage, files_done, files_total, bytes_total, bytes_total);
            }
        });
        hashes
    }

    fn send(&self, stage: Stage, files_done: u64, files_total: u64, bytes: u64, total: u64) {
        if let Some(tx) = self.progress {
            let _ = tx.send(DuplicateProgress {
                stage,
                files_done,
                files_total,
                bytes_done: bytes,
                bytes_total: total,
            });
        }
    }
}

/// Makes the [`DuplicateGroup`] of the candidates `members`.
fn group(index: &Index, candidates: &[Candidate], members: Vec<usize>) -> DuplicateGroup {
    let mtime = |id| index.get(id).map_or(i64::MAX, |e| e.mtime());
    let size = |id| index.get(id).map_or(0, |e| e.size());
    let mut files: Vec<EntryId> = members.iter().map(|&i| candidates[i].id).collect();
    files.sort_by_key(|&id| (mtime(id), id));
    DuplicateGroup {
        len: candidates[members[0]].len,
        reclaimable: files[1..].iter().map(|&id| size(id)).sum(),
        files,
    }
}

/// Groups the values by key. Keeps only the groups of two or more, in the order of their
/// first value. Each group keeps the order of its values.
fn split<K: Hash + Eq>(pairs: impl Iterator<Item = (K, usize)>) -> Vec<Vec<usize>> {
    let mut map: HashMap<K, Vec<usize>> = HashMap::new();
    for (key, value) in pairs {
        map.entry(key).or_default().push(value);
    }
    let mut groups: Vec<Vec<usize>> = map.into_values().filter(|g| g.len() > 1).collect();
    groups.sort_by_key(|g| g[0]);
    groups
}

/// Drops a second path to the same file (same device and inode) from each group. The index
/// counts a hard link one time, so this happens only if a file changed during the scan.
fn dedupe_inodes(groups: Vec<Vec<usize>>, candidates: &[Candidate]) -> Vec<Vec<usize>> {
    groups
        .into_iter()
        .map(|mut g| {
            let mut seen = std::collections::HashSet::new();
            g.retain(|&i| seen.insert((candidates[i].stamp.dev, candidates[i].stamp.ino)));
            g
        })
        .filter(|g| g.len() > 1)
        .collect()
}

/// True if a parent of `id` (below the scan root) is skipped, hidden, a `node_modules`
/// folder, or a bundle, or if the file itself is hidden.
fn is_skipped(index: &Index, id: EntryId, skip: &[EntryId]) -> bool {
    let hidden = |name: &OsStr| name.as_bytes().starts_with(b".");
    let Some(entry) = index.get(id) else {
        return true;
    };
    if hidden(entry.name()) {
        return true;
    }
    let mut current = entry.parent();
    while let Some(dir) = current {
        if skip.contains(&dir) {
            return true;
        }
        let Some(e) = index.get(dir) else { break };
        let Some(parent) = e.parent() else { break }; // the root: its name is a full path
        let name = e.name();
        if hidden(name)
            || name == "node_modules"
            || BUNDLES.iter().any(|ext| has_extension(name, ext))
        {
            return true;
        }
        current = Some(parent);
    }
    false
}

/// Hashes one file. Returns `Interrupted` if the finder was cancelled.
fn hash_file(
    c: &Candidate,
    stage: Stage,
    cancel: &CancelToken,
    bytes_done: &AtomicU64,
) -> io::Result<[u8; 32]> {
    let file = File::open(&c.path)?;
    if Stamp::of(&file.metadata()?) != c.stamp {
        return Err(io::Error::other("the file changed after the scan"));
    }
    let mut hasher = blake3::Hasher::new();
    match stage {
        Stage::Partial if c.len > 2 * PARTIAL => {
            let mut buf = vec![0u8; PARTIAL as usize];
            file.read_exact_at(&mut buf, 0)?;
            hasher.update(&buf);
            file.read_exact_at(&mut buf, c.len - PARTIAL)?;
            hasher.update(&buf);
            bytes_done.fetch_add(2 * PARTIAL, Ordering::Relaxed);
        }
        _ => {
            no_cache(&file);
            let mut buf = vec![0u8; BLOCK.min(c.len as usize).max(1)];
            let mut offset = 0u64;
            while offset < c.len {
                if cancel.is_cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let want = buf.len().min((c.len - offset) as usize);
                file.read_exact_at(&mut buf[..want], offset)?;
                hasher.update(&buf[..want]);
                offset += want as u64;
                bytes_done.fetch_add(want as u64, Ordering::Relaxed);
            }
        }
    }
    if Stamp::of(&file.metadata()?) != c.stamp {
        return Err(io::Error::other(
            "the file changed while the finder read it",
        ));
    }
    Ok(*hasher.finalize().as_bytes())
}

/// Asks macOS not to keep the file in the cache: the finder reads each file one time, and
/// the cache is more useful for the apps of the user.
fn no_cache(file: &File) {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: `fcntl` with `F_NOCACHE` only sets a flag on a valid open descriptor.
        unsafe {
            libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = file;
}

/// Tells when the next progress event is due.
struct Ticker {
    interval: Duration,
    last: Instant,
}

impl Ticker {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: Instant::now(),
        }
    }

    fn due(&mut self) -> bool {
        if self.last.elapsed() >= self.interval {
            self.last = Instant::now();
            true
        } else {
            false
        }
    }
}
