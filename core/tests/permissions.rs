//! Tests for the Full Disk Access check (FR-40, FR-41). The tests use temporary folders. A
//! temporary folder cannot give `EPERM`, so the `Denied` result is tested with
//! `Access::from_probes`. Only the ignored test reads the real home folder.

mod common;

use std::fs;
use std::io;
use std::path::PathBuf;

use common::{Locked, is_root, temp};
use mso_core::permissions::{
    Access, Probe, ProbeResult, check_access, check_access_with, needs_full_disk_access, probe,
};

fn probe_of(result: ProbeResult) -> Probe {
    Probe {
        path: PathBuf::from("/x"),
        result,
    }
}

#[test]
fn only_eperm_needs_full_disk_access() {
    assert!(needs_full_disk_access(&io::Error::from_raw_os_error(
        libc::EPERM
    )));
    assert!(!needs_full_disk_access(&io::Error::from_raw_os_error(
        libc::EACCES
    )));
    assert!(!needs_full_disk_access(&io::Error::from_raw_os_error(
        libc::ENOENT
    )));
    // An error without an OS code is never EPERM, even with the same kind.
    assert!(!needs_full_disk_access(&io::Error::from(
        io::ErrorKind::PermissionDenied
    )));
}

#[test]
fn probe_reads_folders_and_files() {
    let (_dir, root) = temp();
    let empty = root.join("empty");
    let full = root.join("full");
    fs::create_dir(&empty).unwrap();
    fs::create_dir(&full).unwrap();
    fs::write(full.join("a"), b"x").unwrap();

    assert_eq!(probe(&empty), ProbeResult::Readable);
    assert_eq!(probe(&full), ProbeResult::Readable);
    assert_eq!(probe(&full.join("a")), ProbeResult::Readable);
}

#[test]
fn probe_of_a_missing_path() {
    let (_dir, root) = temp();
    fs::write(root.join("file"), b"x").unwrap();

    assert_eq!(probe(&root.join("nothing")), ProbeResult::Missing);
    // A file in place of a folder in the path.
    assert_eq!(probe(&root.join("file/below")), ProbeResult::Missing);
}

#[test]
fn file_mode_refusal_is_not_full_disk_access() {
    if is_root() {
        return;
    }
    let (_dir, root) = temp();
    let locked = root.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("a"), b"x").unwrap();
    let file = root.join("file");
    fs::write(&file, b"x").unwrap();
    let _l1 = Locked::new(&locked, 0o000);
    let _l2 = Locked::new(&file, 0o000);

    let denied = ProbeResult::OtherError(io::ErrorKind::PermissionDenied);
    assert_eq!(probe(&locked), denied);
    assert_eq!(probe(&file), denied);
    assert_eq!(probe(&locked.join("a")), denied);

    // EACCES only: the app cannot find out.
    let report = check_access_with(
        &[locked.clone(), file.clone()],
        std::slice::from_ref(&locked),
    );
    assert_eq!(report.access, Access::Unknown);
    assert!(report.blocked.is_empty());
}

#[test]
fn probe_follows_a_symbolic_link() {
    let (_dir, root) = temp();
    fs::create_dir(root.join("target")).unwrap();
    std::os::unix::fs::symlink(root.join("target"), root.join("link")).unwrap();
    std::os::unix::fs::symlink(root.join("gone"), root.join("broken")).unwrap();

    assert_eq!(probe(&root.join("link")), ProbeResult::Readable);
    assert_eq!(probe(&root.join("broken")), ProbeResult::Missing);
}

#[test]
fn access_from_the_probes() {
    use ProbeResult::*;
    let other = OtherError(io::ErrorKind::PermissionDenied);
    let cases = [
        (vec![], Access::Unknown),
        (vec![Missing, Missing], Access::Unknown),
        (vec![Missing, other], Access::Unknown),
        (vec![NotPermitted], Access::Denied),
        (vec![Missing, NotPermitted, other], Access::Denied),
        (vec![Readable], Access::Granted),
        // One readable probe is enough. A different refusal can have a different cause.
        (vec![NotPermitted, Readable], Access::Granted),
        (vec![Missing, other, Readable], Access::Granted),
    ];
    for (results, expected) in cases {
        let probes: Vec<Probe> = results.iter().copied().map(probe_of).collect();
        assert_eq!(Access::from_probes(&probes), expected, "{results:?}");
    }
}

#[test]
fn report_keeps_each_probe_in_sequence() {
    let (_dir, root) = temp();
    fs::create_dir(root.join("b")).unwrap();
    let paths = vec![root.join("a"), root.join("b"), root.join("c")];

    let report = check_access_with(&paths, &paths);
    assert_eq!(report.access, Access::Granted);
    let got: Vec<_> = report
        .probes
        .iter()
        .map(|p| (p.path.clone(), p.result))
        .collect();
    assert_eq!(
        got,
        vec![
            (root.join("a"), ProbeResult::Missing),
            (root.join("b"), ProbeResult::Readable),
            (root.join("c"), ProbeResult::Missing),
        ]
    );
    // Folders that are missing or readable are not blocked.
    assert!(report.blocked.is_empty());
}

#[test]
fn no_probe_path_gives_unknown() {
    let (_dir, root) = temp();
    let report = check_access(&root);
    assert_eq!(report.access, Access::Unknown);
    assert!(report.blocked.is_empty());
    assert!(
        report
            .probes
            .iter()
            .all(|p| p.result == ProbeResult::Missing)
    );
}

#[test]
fn check_does_not_change_the_disk() {
    let (_dir, root) = temp();
    fs::create_dir_all(root.join("Library/Safari")).unwrap();
    fs::write(root.join("Library/Safari/History.db"), b"x").unwrap();
    fs::create_dir_all(root.join("Library/Application Support/com.apple.TCC")).unwrap();
    fs::write(
        root.join("Library/Application Support/com.apple.TCC/TCC.db"),
        b"x",
    )
    .unwrap();
    let before = common::snapshot(&root);

    let report = check_access(&root);
    assert_eq!(report.access, Access::Granted);
    assert_eq!(common::snapshot(&root), before);
}

/// Reads the real home folder and prints the report. The result depends on the app that runs
/// the tests, so the test does not assert it. Run with:
/// `cargo test -p mso-core --test permissions -- --ignored --nocapture`
#[test]
#[ignore = "reads the real home folder"]
fn real_home_folder() {
    let home = std::env::home_dir().unwrap();
    let report = check_access(&home);
    println!("access: {:?}", report.access);
    for p in &report.probes {
        println!("  probe {:?}: {:?}", p.path, p.result);
    }
    for b in &report.blocked {
        println!("  blocked {b:?}");
    }
    if report.access == Access::Granted {
        assert!(report.blocked.is_empty(), "{:?}", report.blocked);
    }
}
