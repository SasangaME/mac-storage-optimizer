//! Runs the `mso` binary on temporary folders.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MB: u64 = 1_000_000;

fn write_file(path: &Path, len: u64) {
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
fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

fn mso(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mso"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

/// The lines of the table under `title`, up to the next blank line.
fn table<'a>(text: &'a str, title: &str) -> Vec<&'a str> {
    text.lines()
        .skip_while(|l| *l != title)
        .skip(1)
        .take_while(|l| !l.is_empty())
        .collect()
}

#[test]
fn shows_largest_files_and_folders_in_order() {
    let (_guard, root) = temp();
    fs::create_dir_all(root.join("big/inner")).unwrap();
    fs::create_dir(root.join("small")).unwrap();
    write_file(&root.join("big/inner/huge.bin"), 3 * MB);
    write_file(&root.join("big/medium.bin"), 2 * MB);
    write_file(&root.join("small/tiny.bin"), MB);

    let o = mso(&["scan", root.to_str().unwrap(), "--quiet"]);
    assert!(o.status.success(), "{o:?}");
    let text = stdout(&o);

    let files = table(&text, "Largest files");
    assert_eq!(files.len(), 3, "{text}");
    assert!(files[0].ends_with("big/inner/huge.bin"), "{text}");
    assert!(files[1].ends_with("big/medium.bin"), "{text}");
    assert!(files[2].ends_with("small/tiny.bin"), "{text}");
    assert!(files[0].contains("MB"), "{text}");

    let dirs = table(&text, "Largest folders");
    assert_eq!(dirs.len(), 3, "{text}");
    assert!(dirs[0].ends_with("/big"), "{text}");
    assert!(dirs[1].ends_with("/big/inner"), "{text}");
    assert!(dirs[2].ends_with("/small"), "{text}");
}

#[test]
fn top_limits_the_rows_and_filters_select_the_tables() {
    let (_guard, root) = temp();
    for i in 0..5 {
        write_file(&root.join(format!("f{i}")), (i + 1) * MB);
    }
    let r = root.to_str().unwrap();

    let text = stdout(&mso(&["scan", r, "-q", "-n", "2", "--files-only"]));
    let files = table(&text, "Largest files");
    assert_eq!(files.len(), 2, "{text}");
    assert!(files[0].ends_with("/f4"), "{text}");
    assert!(!text.contains("Largest folders"), "{text}");

    let text = stdout(&mso(&["scan", r, "-q", "--dirs-only"]));
    assert!(!text.contains("Largest files"), "{text}");
    assert_eq!(table(&text, "Largest folders"), ["  (none)"], "{text}");
}

#[test]
fn lists_paths_that_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;

    let (_guard, root) = temp();
    let locked = root.join("locked");
    fs::create_dir(&locked).unwrap();
    write_file(&locked.join("secret"), MB);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    let o = mso(&["scan", root.to_str().unwrap(), "-q"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(o.status.success(), "{o:?}");
    let text = stdout(&o);
    // Root can read the folder anyway, so only check when the scan really failed to.
    if text.contains("could not be read") {
        let issues = table(&text, "Paths that could not be read (1):");
        assert_eq!(issues.len(), 1, "{text}");
        assert!(issues[0].contains(locked.to_str().unwrap()), "{text}");
    }
}

#[test]
fn missing_root_fails() {
    let (_guard, root) = temp();
    let o = mso(&["scan", root.join("nope").to_str().unwrap(), "-q"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("cannot read the scan root"));
}
