//! Runs `mso remove`, `mso clean`, and `mso empty-trash` on a fake home folder.
//!
//! `--home` keeps the protected paths, the Trash folder, and the removal log in a temporary
//! folder. `--trash-into` moves items into a temporary folder, not into the real Trash. The
//! answers to the questions are written to stdin.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// A temporary folder with `home` and `bin` (the fake Trash) in it. The real path, because
/// `/var` is a symbolic link on macOS.
struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    bin: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let bin = root.join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&bin).unwrap();
        Self {
            _dir: dir,
            home,
            bin,
        }
    }

    fn file(&self, rel: &str, contents: &[u8]) -> PathBuf {
        let path = self.home.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn log(&self) -> PathBuf {
        self.home
            .join("Library/Application Support/MacStorageOptimizer/removals.jsonl")
    }

    fn log_lines(&self) -> Vec<String> {
        fs::read_to_string(self.log())
            .map(|t| t.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    fn in_bin(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.bin)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Runs `mso COMMAND ARGS --home HOME --trash-into BIN -q` (no `--trash-into` for
    /// `empty-trash`), with `answers` on stdin.
    fn run(&self, command: &str, args: &[&str], answers: &str) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_mso"));
        cmd.arg(command)
            .args(args)
            .arg("--home")
            .arg(&self.home)
            .arg("-q");
        if command != "empty-trash" {
            cmd.arg("--trash-into").arg(&self.bin);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answers.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8(o.stderr.clone()).unwrap()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn remove_dry_run_changes_nothing() {
    let f = Fixture::new();
    let a = f.file("junk/a.bin", &[1; 5000]);
    let out = f.run("remove", &[s(&a), "--dry-run"], "y\n");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Move to the Trash (1 item)"), "{text}");
    assert!(text.contains(s(&a)), "{text}");
    assert!(text.contains("Total     1 file,"), "{text}");
    assert!(text.contains("Dry run. Nothing was changed."), "{text}");
    // No question in Dry Run.
    assert!(!stderr(&out).contains("[y/N]"));
    assert!(a.exists());
    assert!(f.in_bin().is_empty());
    assert!(!f.log().exists(), "Dry Run writes no log");
}

#[test]
fn remove_without_yes_changes_nothing() {
    let f = Fixture::new();
    let a = f.file("junk/a.bin", &[1; 5000]);
    for answer in ["", "n\n", "no\n", "yes please\n", "\n"] {
        let out = f.run("remove", &[s(&a)], answer);
        assert!(out.status.success(), "{answer:?}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("Move 1 file ("),
            "{answer:?}: {}",
            stderr(&out)
        );
        assert!(stdout(&out).contains("Nothing was removed."), "{answer:?}");
        assert!(a.exists(), "{answer:?}");
        assert!(f.in_bin().is_empty(), "{answer:?}");
        assert!(!f.log().exists(), "{answer:?}");
    }
}

#[test]
fn remove_to_trash() {
    let f = Fixture::new();
    let a = f.file("junk/a.bin", &[1; 5000]);
    let dir = f.home.join("junk/folder");
    f.file("junk/folder/x", b"x");
    f.file("junk/folder/y", b"y");
    let out = f.run("remove", &[s(&a), s(&dir)], "y\n");
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("Move 3 files ("), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Moved to the Trash (2 items)"), "{text}");
    assert!(text.contains("is in the Trash. Empty the Trash"), "{text}");
    assert!(!a.exists());
    assert!(!dir.exists());
    assert_eq!(f.in_bin(), ["a.bin", "folder"]);
    let log = f.log_lines();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(
        log.iter().all(|l| l.contains("\"result\":\"removed\"")),
        "{log:?}"
    );
}

#[test]
fn remove_relative_path() {
    let f = Fixture::new();
    let a = f.file("junk/a.bin", b"a");
    let out = Command::new(env!("CARGO_BIN_EXE_mso"))
        .current_dir(f.home.join("junk"))
        .args(["remove", "../junk/a.bin", "--dry-run", "--home"])
        .arg(&f.home)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains(s(&a)), "{}", stdout(&out));
}

#[test]
fn remove_protected_path_is_refused() {
    let f = Fixture::new();
    let doc = f.file("Documents/keep.txt", b"keep");
    let documents = f.home.join("Documents");
    let upper = f.home.join("DOCUMENTS");
    let out = f.run("remove", &[s(&documents), s(&upper)], "y\n");
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let text = stdout(&out);
    assert!(text.contains("Not included (2)"), "{text}");
    assert!(text.contains("the path is protected"), "{text}");
    assert!(text.contains("Nothing to remove."), "{text}");
    assert!(!stderr(&out).contains("[y/N]"));
    assert!(doc.exists());
    assert!(f.in_bin().is_empty());

    // A protected path with a path that can be removed: only the second one is removed.
    let a = f.file("junk/a.bin", b"a");
    let out = f.run("remove", &[s(&documents), s(&a)], "y\n");
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(doc.exists());
    assert!(!a.exists());
    assert_eq!(f.in_bin(), ["a.bin"]);
}

#[test]
fn remove_missing_path() {
    let f = Fixture::new();
    let missing = f.home.join("nothing-here");
    let out = f.run("remove", &[s(&missing)], "y\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("the path does not exist"));
}

#[test]
fn permanent_needs_the_setting() {
    let f = Fixture::new();
    let a = f.file("junk/a.bin", b"a");
    let out = f.run("remove", &[s(&a), "--permanent"], "y\ndelete\n");
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("permanent removal is not turned on"),
        "{}",
        stderr(&out)
    );
    assert!(a.exists());
    assert!(!f.log().exists());
}

#[test]
fn permanent_needs_the_second_confirmation() {
    let f = Fixture::new();
    let a = f.file("junk/a.bin", b"a");
    for answer in ["y\n", "y\nyes\n", "y\nDELETE\n", "n\ndelete\n"] {
        let out = f.run(
            "remove",
            &[s(&a), "--permanent", "--allow-permanent"],
            answer,
        );
        assert!(out.status.success(), "{answer:?}");
        assert!(stdout(&out).contains("Nothing was removed."), "{answer:?}");
        assert!(a.exists(), "{answer:?}");
        assert!(!f.log().exists(), "{answer:?}");
    }

    let out = f.run(
        "remove",
        &[s(&a), "--permanent", "--allow-permanent"],
        "y\ndelete\n",
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("Remove 1 file ("), "{err}");
    assert!(err.contains("Type \"delete\""), "{err}");
    let text = stdout(&out);
    assert!(text.contains("Removed permanently (1 item)"), "{text}");
    assert!(text.contains("is free again"), "{text}");
    assert!(!a.exists());
    assert!(f.in_bin().is_empty(), "not moved to the Trash");
    let log = f.log_lines();
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("\"method\":\"permanent\""), "{log:?}");
}

/// A fake home with a cache, a log folder, and a document.
fn sample_home(f: &Fixture) {
    f.file("Library/Caches/com.example.app/blob", &[7; 30_000]);
    f.file("Library/Caches/com.example.app/data/more", &[8; 10_000]);
    f.file("Library/Logs/App/app.log", &[9; 2_000]);
    f.file("Documents/report.txt", b"keep");
}

#[test]
fn clean_dry_run_changes_nothing() {
    let f = Fixture::new();
    sample_home(&f);
    let home = s(&f.home).to_owned();
    let out = f.run("clean", &[&home, "--category", "cache", "--dry-run"], "y\n");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Move to the Trash (1 item)"), "{text}");
    assert!(text.contains("Library/Caches/com.example.app"), "{text}");
    assert!(text.contains("Total     2 files,"), "{text}");
    assert!(text.contains("Dry run. Nothing was changed."), "{text}");
    assert!(f.home.join("Library/Caches/com.example.app/blob").exists());
    assert!(f.in_bin().is_empty());
    assert!(!f.log().exists());
}

#[test]
fn clean_category() {
    let f = Fixture::new();
    sample_home(&f);
    let home = s(&f.home).to_owned();
    let out = f.run("clean", &[&home, "-c", "cache", "-c", "log"], "y\n");
    assert!(out.status.success(), "{}\n{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("Moved to the Trash (2 items)"));
    assert!(!f.home.join("Library/Caches/com.example.app").exists());
    assert!(!f.home.join("Library/Logs/App").exists());
    // The protected folders stay.
    assert!(f.home.join("Library/Caches").is_dir());
    assert!(f.home.join("Library/Logs").is_dir());
    assert!(f.home.join("Documents/report.txt").exists());
    assert_eq!(f.in_bin(), ["App", "com.example.app"]);
    assert_eq!(f.log_lines().len(), 2);
}

#[test]
fn clean_needs_a_category() {
    let f = Fixture::new();
    let home = s(&f.home).to_owned();
    let out = f.run("clean", &[&home], "y\n");
    assert_eq!(out.status.code(), Some(2), "a usage error");
}

#[test]
fn clean_duplicates_keeps_one_copy() {
    let f = Fixture::new();
    let contents: Vec<u8> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
    let first = f.file("photos/a.jpg", &contents);
    let second = f.file("photos/copy/a.jpg", &contents);
    let home = s(&f.home).to_owned();
    let out = f.run("clean", &[&home, "-c", "duplicate"], "y\n");
    assert!(out.status.success(), "{}\n{}", stdout(&out), stderr(&out));
    assert_eq!(f.in_bin(), ["a.jpg"]);
    assert_ne!(first.exists(), second.exists(), "exactly one copy stays");
}

#[test]
fn clean_trash_category_points_to_empty_trash() {
    let f = Fixture::new();
    let old = f.file(".Trash/old.mov", &[1; 4000]);
    let home = s(&f.home).to_owned();
    let out = f.run("clean", &[&home, "-c", "trash"], "y\n");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("Use `mso empty-trash`"), "{text}");
    assert!(text.contains("Nothing to remove."), "{text}");
    assert!(old.exists());
}

#[test]
fn empty_trash() {
    let f = Fixture::new();
    let a = f.file(".Trash/a.mov", &[1; 4000]);
    let b = f.file(".Trash/folder/b.txt", b"b");

    let out = f.run("empty-trash", &["--dry-run"], "y\ndelete\n");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("Remove permanently from the Trash (2 items)"),
        "{text}"
    );
    assert!(text.contains("Dry run. Nothing was changed."), "{text}");
    assert!(a.exists() && b.exists());

    // Emptying the Trash does not need --allow-permanent, but it needs "delete".
    let out = f.run("empty-trash", &[], "y\n");
    assert!(out.status.success());
    assert!(stdout(&out).contains("Nothing was removed."));
    assert!(a.exists() && b.exists());
    assert!(!f.log().exists());

    let out = f.run("empty-trash", &[], "y\ndelete\n");
    assert!(out.status.success(), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("Empty the Trash: remove 2 files ("), "{err}");
    let text = stdout(&out);
    assert!(text.contains("Removed permanently (2 items)"), "{text}");
    assert!(!a.exists());
    assert!(!f.home.join(".Trash/folder").exists());
    assert!(f.home.join(".Trash").is_dir(), "the Trash folder stays");
    assert_eq!(f.log_lines().len(), 2);

    let out = f.run("empty-trash", &[], "");
    assert!(out.status.success());
    assert!(stdout(&out).contains("Nothing to remove."));
}

#[test]
fn log_flag() {
    let f = Fixture::new();
    let a = f.file("junk/a.bin", b"a");
    let log = f.home.join("custom.jsonl");
    let out = f.run("remove", &[s(&a), "--log", s(&log)], "y\n");
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains(s(&log)));
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
    assert!(!f.log().exists());
}

/// Path, kind, length, inode, and date of last change of everything below `root`.
fn tree_state(root: &Path) -> Vec<(PathBuf, bool, u64, u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        let md = fs::symlink_metadata(&p).unwrap();
        if md.is_dir() {
            for e in fs::read_dir(&p).unwrap() {
                stack.push(e.unwrap().path());
            }
        }
        out.push((
            p,
            md.is_dir(),
            md.len(),
            md.ino(),
            md.mtime(),
            md.mtime_nsec(),
        ));
    }
    out.sort();
    out
}

/// M3 milestone test: Dry Run does not change the disk, through each command and each
/// method, even when the answers "y" and "delete" are on stdin.
#[test]
fn dry_run_through_each_command_does_not_change_the_disk() {
    let f = Fixture::new();
    sample_home(&f);
    let contents: Vec<u8> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
    f.file("photos/a.jpg", &contents);
    f.file("photos/copy/a.jpg", &contents);
    f.file("Downloads/Setup.dmg", &[3; 5000]);
    f.file(".Trash/old.mov", &[1; 4000]);
    let root = f.home.parent().unwrap().to_path_buf();
    let before = tree_state(&root);

    let home = s(&f.home).to_owned();
    let cache = f.home.join("Library/Caches/com.example.app");
    let all = [
        "-c",
        "large",
        "-c",
        "old",
        "-c",
        "duplicate",
        "-c",
        "cache",
        "-c",
        "developer",
        "-c",
        "installer",
        "-c",
        "device-backup",
        "-c",
        "log",
        "-c",
        "trash",
        "--large-limit",
        "1KB",
        "--age",
        "0d",
    ];
    let permanent = ["--permanent", "--allow-permanent"];
    let runs: Vec<(&str, Vec<&str>)> = vec![
        ("remove", vec![s(&cache), "--dry-run"]),
        (
            "remove",
            [vec![s(&cache), "--dry-run"], permanent.to_vec()].concat(),
        ),
        (
            "clean",
            [vec![home.as_str(), "--dry-run"], all.to_vec()].concat(),
        ),
        (
            "clean",
            [
                vec![home.as_str(), "--dry-run"],
                all.to_vec(),
                permanent.to_vec(),
            ]
            .concat(),
        ),
        ("empty-trash", vec!["--dry-run"]),
    ];
    for (command, args) in runs {
        let out = f.run(command, &args, "y\ndelete\n");
        assert!(out.status.success(), "{command} {args:?}: {}", stderr(&out));
        let text = stdout(&out);
        assert!(text.contains("Dry run. Nothing was changed."), "{text}");
        assert!(
            !text.contains("Total     0 files"),
            "{command} {args:?}: {text}"
        );
        assert!(!stderr(&out).contains("[y/N]"), "no question in Dry Run");
        assert_eq!(tree_state(&root), before, "{command} {args:?}");
    }
    assert!(!f.log().exists());
}
