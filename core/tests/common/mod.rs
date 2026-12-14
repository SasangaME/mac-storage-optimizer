//! Helpers shared by the integration tests. Each test makes its own temporary folder.

#![allow(dead_code)] // Each test file uses only some of the helpers.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use mso_core::index::Index;
use mso_core::scanner::{CancelToken, Scan, ScanOptions, scan};

pub const MIB: u64 = 1024 * 1024;

/// Scans `root` with the default options.
pub fn run(root: &Path) -> Scan {
    scan(root, &ScanOptions::default(), &CancelToken::new(), None).unwrap()
}

/// The size the index gives for `path`.
pub fn size_of(index: &Index, path: &Path) -> u64 {
    let (id, _) = index
        .iter()
        .find(|(id, _)| index.path(*id).as_deref() == Some(path))
        .unwrap_or_else(|| panic!("{path:?} is not in the index"));
    index.get(id).unwrap().size()
}

/// Writes `len` bytes that are not zero, so that the file system allocates real blocks.
pub fn write_file(path: &Path, len: u64) {
    let mut f = File::create(path).unwrap();
    let chunk = vec![0xABu8; 64 * 1024];
    let mut left = len;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        f.write_all(&chunk[..n]).unwrap();
        left -= n as u64;
    }
    f.sync_all().unwrap();
}

/// A temporary folder with its real path, because `/var` is a symbolic link on macOS.
pub fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

/// Makes an APFS clone of `from` at `to` with `cp -c`. `false` if the volume cannot.
pub fn clone_file(from: &Path, to: &Path) -> bool {
    cfg!(target_os = "macos")
        && Command::new("cp")
            .arg("-c")
            .arg(from)
            .arg(to)
            .status()
            .is_ok_and(|s| s.success())
}

/// `true` if the tests run as root. Root can read every folder, so permission tests skip.
pub fn is_root() -> bool {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Sets the mode of `path`, and sets it back to `0o755` when dropped. Thus `tempfile` can
/// remove the folder, even if an assertion fails.
pub struct Locked(PathBuf);

impl Locked {
    pub fn new(path: &Path, mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        Self(path.to_path_buf())
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

/// The state of a folder tree, to show that an operation did not change the disk.
pub type Snapshot = BTreeMap<PathBuf, (bool, u64, u32, u64, i64, i64)>;

/// Path, kind, length, mode, inode, and date of last change of everything below `root`.
pub fn snapshot(root: &Path) -> Snapshot {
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
