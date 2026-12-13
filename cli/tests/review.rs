//! Runs `mso review` on a fake home folder. `--home` keeps the tests away from the real home
//! folder, and `--now` makes the age rule stable.

use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, UNIX_EPOCH};

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

/// A temporary folder with its real path, because `/var` is a symbolic link on macOS.
fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    (dir, root)
}

/// Writes `len` bytes of a pattern that depends on `seed`, with the dates `days_ago` days
/// before `NOW`.
fn file(home: &Path, rel: &str, len: usize, seed: u8, days_ago: i64) {
    let path = home.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes: Vec<u8> = (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect();
    fs::write(&path, bytes).unwrap();
    let at = UNIX_EPOCH + Duration::from_secs((NOW - days_ago * DAY) as u64);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(at).set_accessed(at))
        .unwrap();
}

/// Runs `mso review HOME --home HOME --now NOW -q` with `args` after it.
fn review(home: &Path, args: &[&str]) -> Output {
    let home = home.to_str().unwrap();
    Command::new(env!("CARGO_BIN_EXE_mso"))
        .args([
            "review",
            home,
            "--home",
            home,
            "--now",
            &NOW.to_string(),
            "-q",
        ])
        .args(args)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

/// The words of the summary row of `title`, after the title.
fn summary<'a>(text: &'a str, title: &str) -> Option<Vec<&'a str>> {
    let summary = text.split("\n\n").find(|b| b.starts_with("Category"))?;
    summary
        .lines()
        .find_map(|l| l.strip_prefix(title))
        .map(|rest| rest.split_whitespace().collect())
}

/// The lines of the table of `title`, without its heading.
fn table<'a>(text: &'a str, title: &str) -> Vec<&'a str> {
    text.split("\n\n")
        .find(|b| b.starts_with(&format!("{title} (")))
        .map_or_else(Vec::new, |b| b.lines().skip(1).collect())
}

/// A fake home with one item in most categories.
fn sample_home(home: &Path) {
    file(home, "Library/Caches/com.example.app/blob", 300_000, 1, 0);
    file(home, "Library/Logs/App/app.log", 20_000, 2, 0);
    file(home, "Downloads/Setup.dmg", 200_000, 3, 0);
    file(home, "code/web/package.json", 10, 4, 0);
    file(home, "code/web/node_modules/pkg/index.js", 50_000, 5, 0);
    file(home, "docs/big.mov", 3_000_000, 6, 0);
    file(home, "docs/old-report.pdf", 1_500_000, 7, 800);
    file(home, ".Trash/deleted.bin", 40_000, 8, 0);
}

#[test]
fn shows_each_category_with_size_date_path_and_reason() {
    let (_guard, home) = temp();
    sample_home(&home);
    let o = review(&home, &["--large-limit", "2MB"]);
    assert!(o.status.success(), "{o:?}");
    let text = stdout(&o);

    for (title, count) in [
        ("Large files", "1"),
        ("Old files", "1"),
        ("Caches", "1"),
        ("Developer files", "1"),
        ("Downloads and installers", "1"),
        ("Logs", "1"),
        ("Trash", "1"),
        ("Device backups", "0"),
    ] {
        let row = summary(&text, title).unwrap_or_else(|| panic!("no row {title}\n{text}"));
        assert_eq!(row[0], count, "{title}\n{text}");
    }
    assert_eq!(
        summary(&text, "Duplicates").unwrap()[2..4],
        ["Not", "searched."]
    );

    let large = table(&text, "Large files");
    assert_eq!(large.len(), 2, "{text}");
    assert!(large[0].contains("3.0 MB"), "{text}");
    assert!(large[0].ends_with(&format!("{}", home.join("docs/big.mov").display())));
    assert!(large[1].trim().starts_with("Larger than 2.0 MB."), "{text}");

    let old = table(&text, "Old files");
    assert!(old[0].contains("2024-11-06"), "{text}"); // NOW − 800 days
    assert!(old[0].ends_with("docs/old-report.pdf"), "{text}");
    assert!(old[1].contains("Not opened or changed since 2024-11-06."));

    let cache = table(&text, "Caches");
    assert!(
        cache[0].ends_with("Library/Caches/com.example.app"),
        "{text}"
    );
    let dev = table(&text, "Developer files");
    assert!(dev[0].ends_with("code/web/node_modules"), "{text}");
    assert!(table(&text, "Device backups").is_empty());
}

#[test]
fn category_filter_and_top_limit() {
    let (_guard, home) = temp();
    for i in 0..4 {
        file(
            &home,
            &format!("Library/Caches/app{i}/blob"),
            10_000 * (i + 1),
            1,
            0,
        );
    }
    file(&home, "Downloads/Setup.dmg", 10_000, 2, 0);

    let o = review(&home, &["--category", "cache", "-n", "2"]);
    assert!(o.status.success(), "{o:?}");
    let text = stdout(&o);
    assert!(
        summary(&text, "Downloads and installers").is_none(),
        "{text}"
    );
    assert!(summary(&text, "Duplicates").is_none(), "{text}");
    assert_eq!(summary(&text, "Caches").unwrap()[0], "4");

    let cache = table(&text, "Caches");
    assert_eq!(cache.len(), 2 * 2 + 1, "{text}");
    assert!(cache[0].ends_with("app3"), "{text}"); // the largest first
    assert!(cache[2].ends_with("app2"), "{text}");
    assert!(cache[4].contains("and 2 more"), "{text}");
}

#[test]
fn duplicates_only_with_the_flag() {
    let (_guard, home) = temp();
    file(&home, "docs/a.bin", 2_000_000, 9, 100);
    file(&home, "docs/b.bin", 2_000_000, 9, 10);
    file(&home, "docs/other.bin", 2_000_000, 8, 10);

    let text = stdout(&review(&home, &[]));
    assert!(table(&text, "Duplicates").is_empty(), "{text}");

    for args in [&["--duplicates"][..], &["--category", "duplicate"]] {
        let o = review(&home, args);
        assert!(o.status.success(), "{o:?}");
        let text = stdout(&o);
        assert!(text.contains("Compared  1 group of duplicates"), "{text}");
        assert_eq!(summary(&text, "Duplicates").unwrap()[0], "1", "{text}");
        let dups = table(&text, "Duplicates");
        // a.bin is older, so it is kept: only b.bin is an item.
        assert_eq!(dups.len(), 2, "{text}");
        assert!(dups[0].ends_with("docs/b.bin"), "{text}");
        assert!(dups[1].contains("One of 2 files with the same contents."));
    }
}

#[test]
fn total_counts_each_file_one_time() {
    let (_guard, home) = temp();
    // One file that is in a cache folder and is also large: two items, the same space.
    file(&home, "Library/Caches/app/huge.bin", 3_000_000, 1, 0);
    let text = stdout(&review(&home, &["--large-limit", "1MB"]));
    let cache = summary(&text, "Caches").unwrap();
    let large = summary(&text, "Large files").unwrap();
    let all = summary(&text, "All categories").unwrap();
    assert_eq!(all[0], "2", "{text}");
    assert_eq!(all[1..3], cache[1..3], "{text}");
    assert_eq!(large[1..3], cache[1..3], "{text}");
}

#[test]
fn age_option_changes_the_limit() {
    let (_guard, home) = temp();
    file(&home, "docs/report.pdf", 1_500_000, 1, 100);
    let text = stdout(&review(&home, &[]));
    assert_eq!(summary(&text, "Old files").unwrap()[0], "0", "{text}");
    let text = stdout(&review(&home, &["--age", "90d"]));
    assert_eq!(summary(&text, "Old files").unwrap()[0], "1", "{text}");
}

#[test]
fn bad_options_are_errors() {
    let (_guard, home) = temp();
    for args in [
        &["--category", "photos"][..],
        &["--large-limit", "big"],
        &["--age", "soon"],
    ] {
        let o = review(&home, args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {o:?}");
        assert!(!o.stderr.is_empty());
    }
}
