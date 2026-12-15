//! Full Disk Access (FR-40, FR-41): does the app have it, and which folders can it not read
//! without it?
//!
//! # How the check works
//!
//! macOS has no public API that tells if an app has Full Disk Access. Thus the check tries to
//! read some folders and files that only Full Disk Access opens ([`PROBES`]), and it examines
//! the error:
//!
//! - One probe can be read: [`Access::Granted`].
//! - No probe can be read, and one or more fail with `EPERM` ("Operation not permitted"):
//!   [`Access::Denied`]. macOS gives `EPERM` when its privacy protection (TCC) refuses
//!   access. A refusal because of the file mode is `EACCES`, which is a different error.
//! - All other results: [`Access::Unknown`]. The app must continue to work with this result.
//!
//! The check only opens and reads. It never writes. It does not read
//! `~/Library/Containers` or `~/Library/Group Containers`, because on new macOS versions,
//! access to the data of a different app can show a prompt to the user.
//!
//! # The responsible app
//!
//! macOS gives Full Disk Access to the *responsible* app. When `mso` runs in a terminal, the
//! result is true for the terminal app (Terminal, iTerm, VS Code), not for `mso`.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

/// The URL that opens System Settings → Privacy & Security → Full Disk Access.
pub const SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

/// The paths that the check tries, relative to the home folder. Only Full Disk Access opens
/// them. The first one that exists and can be read gives [`Access::Granted`].
pub const PROBES: &[&str] = &[
    "Library/Application Support/com.apple.TCC/TCC.db",
    "Library/Safari",
    "Library/Mail",
    "Library/Messages",
    ".Trash",
];

/// Folders below the home folder that macOS protects with Full Disk Access (FR-41). The
/// report lists only the folders that exist on this Mac and that the app cannot read.
pub const KNOWN_BLOCKED: &[&str] = &[
    ".Trash",
    "Library/Accounts",
    "Library/Application Support/AddressBook",
    "Library/Application Support/CallHistoryDB",
    "Library/Application Support/CallHistoryTransactions",
    "Library/Application Support/com.apple.TCC",
    "Library/Application Support/FileProvider",
    "Library/Application Support/Knowledge",
    "Library/Autosave Information",
    "Library/Biome",
    "Library/Calendars",
    "Library/Cookies",
    "Library/DuetExpertCenter",
    "Library/HomeKit",
    "Library/IdentityServices",
    "Library/Mail",
    "Library/Messages",
    "Library/Metadata/CoreSpotlight",
    "Library/Reminders",
    "Library/Safari",
    "Library/Sharing",
    "Library/Suggestions",
    "Library/Trial",
];

/// Does the app have Full Disk Access?
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Access {
    /// The app can read a path that only Full Disk Access opens.
    Granted,
    /// macOS refused access to a path that only Full Disk Access opens.
    Denied,
    /// The check could not find out, for example because no probe path exists.
    Unknown,
}

impl Access {
    /// The result for a set of probes. See the [module documentation](self).
    pub fn from_probes(probes: &[Probe]) -> Self {
        if probes.iter().any(|p| p.result == ProbeResult::Readable) {
            Access::Granted
        } else if probes.iter().any(|p| p.result == ProbeResult::NotPermitted) {
            Access::Denied
        } else {
            Access::Unknown
        }
    }
}

/// The result of an attempt to read one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProbeResult {
    /// The app opened the path and read it.
    Readable,
    /// macOS refused access with `EPERM`. Usually, the app has no Full Disk Access.
    NotPermitted,
    /// The path does not exist.
    Missing,
    /// A different error, for example `EACCES` because of the file mode.
    OtherError(io::ErrorKind),
}

/// One path that the check tried, and the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub path: PathBuf,
    pub result: ProbeResult,
}

/// The result of [`check_access`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessReport {
    pub access: Access,
    /// Each path that the check tried, in sequence, with its result.
    pub probes: Vec<Probe>,
    /// The known folders that exist and that macOS does not let the app read (FR-41).
    pub blocked: Vec<PathBuf>,
}

/// Finds out if the app has Full Disk Access, with the [`PROBES`] and the [`KNOWN_BLOCKED`]
/// folders below `home`. Reads the disk, but never writes.
pub fn check_access(home: &Path) -> AccessReport {
    let probes: Vec<PathBuf> = PROBES.iter().map(|p| home.join(p)).collect();
    let known: Vec<PathBuf> = KNOWN_BLOCKED.iter().map(|p| home.join(p)).collect();
    check_access_with(&probes, &known)
}

/// The same as [`check_access`], with the paths that the caller gives. For tests.
pub fn check_access_with(probes: &[PathBuf], known: &[PathBuf]) -> AccessReport {
    let probes: Vec<Probe> = probes
        .iter()
        .map(|path| Probe {
            path: path.clone(),
            result: probe(path),
        })
        .collect();
    let blocked = known
        .iter()
        .filter(|path| probe(path) == ProbeResult::NotPermitted)
        .cloned()
        .collect();
    AccessReport {
        access: Access::from_probes(&probes),
        probes,
        blocked,
    }
}

/// Tries to read `path`. A folder is opened and its first entry is read. A file is opened for
/// reading. A symbolic link is followed.
pub fn probe(path: &Path) -> ProbeResult {
    let attempt = || -> io::Result<()> {
        if fs::metadata(path)?.is_dir() {
            if let Some(entry) = fs::read_dir(path)?.next() {
                entry?;
            }
        } else {
            File::open(path)?;
        }
        Ok(())
    };
    match attempt() {
        Ok(()) => ProbeResult::Readable,
        Err(e) if needs_full_disk_access(&e) => ProbeResult::NotPermitted,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ProbeResult::Missing,
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => ProbeResult::Missing,
        Err(e) => ProbeResult::OtherError(e.kind()),
    }
}

/// `true` if `error` is `EPERM`, the error that macOS gives when its privacy protection
/// refuses access. Below the home folder, this usually means that the app has no Full Disk
/// Access. `EACCES` (the file mode) gives `false`.
///
/// `EPERM` also has other causes, for example System Integrity Protection or the
/// "immutable" flag. Thus the result is a strong hint, not a proof.
pub fn needs_full_disk_access(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_relative_and_simple() {
        for p in PROBES.iter().chain(KNOWN_BLOCKED) {
            let path = Path::new(p);
            assert!(path.is_relative(), "{p}");
            assert!(
                path.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "{p}"
            );
            // Containers of other apps can show a prompt. Never probe them.
            assert!(!p.contains("Containers"), "{p}");
        }
    }

    #[test]
    fn known_blocked_has_no_duplicates() {
        let mut list = KNOWN_BLOCKED.to_vec();
        list.sort_unstable();
        list.dedup();
        assert_eq!(list.len(), KNOWN_BLOCKED.len());
    }
}
