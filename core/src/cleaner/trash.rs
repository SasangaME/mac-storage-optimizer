//! Moves items to the Trash (FR-30).
//!
//! [`SystemTrash`] uses `NSFileManager trashItemAtURL:resultingItemURL:error:`. It uses the
//! correct Trash for each volume (`~/.Trash`, or `/Volumes/X/.Trashes/<uid>`), changes the name
//! if the Trash already has an item with that name, and gives the new path for the log.
//! It moves a symbolic link itself, not its target.
//!
//! Finder's "Put Back" works only for items that Finder moved. The removal log keeps the
//! original path and the Trash path, so the app can move an item back later.
//!
//! [`FolderTrash`] moves items into a folder that the caller gives. The tests use it, so that
//! they do not fill the Trash of the developer.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Something that moves an item to a Trash.
pub trait Trash {
    /// Moves `path` (a file, a folder, or a symbolic link, not its target) to the Trash.
    /// Returns the new path of the item.
    fn move_to_trash(&self, path: &Path) -> io::Result<PathBuf>;
}

/// The macOS Trash.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTrash;

#[cfg(target_os = "macos")]
impl Trash for SystemTrash {
    fn move_to_trash(&self, path: &Path) -> io::Result<PathBuf> {
        use std::ffi::CStr;
        use std::ptr::NonNull;

        use objc2_foundation::{NSFileManager, NSURL};

        let c_path = c_path(path)?;
        let is_dir = std::fs::symlink_metadata(path)?.is_dir();
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: `c_path` is a valid C string, and it lives until the end of this block.
            let url = unsafe {
                NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                    NonNull::new(c_path.as_ptr().cast_mut()).expect("CString is not null"),
                    is_dir,
                    None,
                )
            };
            let manager = NSFileManager::defaultManager();
            let mut result = None;
            manager
                .trashItemAtURL_resultingItemURL_error(&url, Some(&mut result))
                .map_err(|e| ns_error_to_io(&e))?;
            let result = result.ok_or_else(|| io::Error::other("the Trash gave no new path"))?;
            // SAFETY: `fileSystemRepresentation` returns a C string that the URL owns. It is
            // copied before the URL is released.
            let bytes = unsafe { CStr::from_ptr(result.fileSystemRepresentation().as_ptr()) };
            Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes.to_bytes())))
        })
    }
}

#[cfg(not(target_os = "macos"))]
impl Trash for SystemTrash {
    fn move_to_trash(&self, _path: &Path) -> io::Result<PathBuf> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the Trash is only available on macOS",
        ))
    }
}

/// Changes an `NSError` into an `io::Error`. POSIX errors keep their error number.
#[cfg(target_os = "macos")]
fn ns_error_to_io(e: &objc2_foundation::NSError) -> io::Error {
    // Codes of `NSCocoaErrorDomain`, from `FoundationErrors.h`.
    const NO_SUCH_FILE: isize = 4;
    const READ_NO_PERMISSION: isize = 257;
    const WRITE_NO_PERMISSION: isize = 513;

    let domain = e.domain().to_string();
    let code = e.code();
    let text = e.localizedDescription().to_string();
    if domain == "NSPOSIXErrorDomain" {
        return io::Error::from_raw_os_error(code as i32);
    }
    let kind = match (domain.as_str(), code) {
        ("NSCocoaErrorDomain", NO_SUCH_FILE) => io::ErrorKind::NotFound,
        ("NSCocoaErrorDomain", READ_NO_PERMISSION | WRITE_NO_PERMISSION) => {
            io::ErrorKind::PermissionDenied
        }
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, text)
}

/// A Trash in a folder that the caller gives. For tests.
///
/// An item keeps its name. If the folder already has an item with that name, a number is
/// added: `name 2`, `name 3`, and so on. The folder must be on the same volume as the items.
#[derive(Debug, Clone)]
pub struct FolderTrash {
    folder: PathBuf,
}

impl FolderTrash {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Trash for FolderTrash {
    fn move_to_trash(&self, path: &Path) -> io::Result<PathBuf> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no name"))?;
        let from = c_path(path)?;
        for n in 1u32.. {
            let mut target_name = name.to_os_string();
            if n > 1 {
                target_name.push(format!(" {n}"));
            }
            let target = self.folder.join(&target_name);
            match rename_excl(&from, &c_path(&target)?) {
                Ok(()) => return Ok(target),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!("u32 names ran out")
    }
}

/// Renames `from` to `to`. Fails with `AlreadyExists` if `to` exists, and never replaces it.
#[cfg(target_os = "macos")]
fn rename_excl(from: &CString, to: &CString) -> io::Result<()> {
    // SAFETY: both are valid C strings.
    let rc = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn rename_excl(from: &CString, to: &CString) -> io::Result<()> {
    use std::ffi::OsStr;
    let to = Path::new(OsStr::from_bytes(to.as_bytes()));
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(OsStr::from_bytes(from.as_bytes()), to)
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the path contains a NUL byte"))
}
