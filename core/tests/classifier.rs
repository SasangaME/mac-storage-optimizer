//! Integration tests for the classifier (M2): a fake home folder on the disk, scanned, then
//! classified.

mod common;

use std::fs::{self, File, FileTimes};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use common::{MIB, run, temp, write_file};
use mso_core::classifier::{Category, CategorySet, ClassifyOptions, FolderKind, Reason, classify};

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

/// Sets the date of last change and the date of last access of `path`, in days before `NOW`.
fn set_dates(path: &Path, mtime_days_ago: i64, atime_days_ago: i64) {
    let at = |days: i64| UNIX_EPOCH + Duration::from_secs((NOW - days * DAY) as u64);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(
            FileTimes::new()
                .set_modified(at(mtime_days_ago))
                .set_accessed(at(atime_days_ago)),
        )
        .unwrap();
}

fn options(home: &Path) -> ClassifyOptions {
    ClassifyOptions {
        home: home.to_path_buf(),
        large_limit: 4 * MIB,
        age_limit_days: 365,
        old_min_size: MIB,
        large_log_limit: 2 * MIB,
        now: NOW,
        categories: CategorySet::all(),
    }
}

/// The items as (path relative to home, category, reason), sorted.
fn classified(home: &Path) -> Vec<(String, Category, Reason)> {
    let scan = run(home);
    assert!(scan.issues.is_empty(), "{:?}", scan.issues);
    let index = &scan.index;
    let mut items: Vec<_> = classify(index, &options(home))
        .into_iter()
        .map(|i| {
            let path = index.path(i.id).unwrap();
            let rel = path
                .strip_prefix(home)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            (rel, i.category, i.reason)
        })
        .collect();
    items.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    items
}

#[test]
fn large_and_old_files_use_both_dates() {
    let (_guard, home) = temp();
    fs::create_dir_all(home.join("docs")).unwrap();
    let file = |name: &str, len, mtime, atime| {
        let p = home.join(name);
        write_file(&p, len);
        set_dates(&p, mtime, atime);
    };
    file("docs/big-new.mov", 5 * MIB, 0, 0);
    file("docs/big-old.mov", 5 * MIB, 800, 900);
    file("docs/old.pdf", 2 * MIB, 400, 500);
    file("docs/read-last-week.pdf", 2 * MIB, 800, 7);
    file("docs/changed-last-week.pdf", 2 * MIB, 7, 800);
    file("docs/old-but-tiny.txt", 1000, 800, 800);

    let old = |days| Reason::NotUsedSince {
        newest: NOW - days * DAY,
        limit_days: 365,
    };
    let large = Reason::LargerThan { limit: 4 * MIB };
    assert_eq!(
        classified(&home),
        [
            ("docs/big-new.mov".into(), Category::Large, large),
            ("docs/big-old.mov".into(), Category::Large, large),
            ("docs/big-old.mov".into(), Category::Old, old(800)),
            ("docs/old.pdf".into(), Category::Old, old(400)),
        ]
    );
}

#[test]
fn path_rules_on_a_fake_home() {
    let (_guard, home) = temp();
    let file = |rel: &str, len| {
        let p = home.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        write_file(&p, len);
    };
    file("Library/Caches/com.example.app/blob", 64 * 1024);
    file("Library/Logs/App/app.log", 64 * 1024);
    file("Downloads/Setup.DMG", 64 * 1024);
    file("Downloads/notes.txt", 64 * 1024);
    file("Desktop/Other.dmg", 64 * 1024);
    file("code/web/package.json", 10);
    file("code/web/node_modules/a/node_modules/b/index.js", 64 * 1024);
    file("code/web/node_modules/a/package.json", 10);
    file("code/lib/target/x", 64 * 1024); // no Cargo.toml
    file("code/server/out.log", 3 * MIB);
    file(".Trash/deleted.bin", 64 * 1024);

    // The files have today's date, less than one year before NOW, so no file is old.
    assert_eq!(
        classified(&home),
        [
            (".Trash".into(), Category::Trash, Reason::TrashFolder),
            (
                "Downloads/Setup.DMG".into(),
                Category::Installer,
                Reason::InstallerInDownloads { ext: "dmg" }
            ),
            (
                "Library/Caches/com.example.app".into(),
                Category::Cache,
                Reason::InFolder {
                    kind: FolderKind::AppCache
                }
            ),
            (
                "Library/Logs/App".into(),
                Category::Log,
                Reason::InFolder {
                    kind: FolderKind::Logs
                }
            ),
            (
                "code/server/out.log".into(),
                Category::Log,
                Reason::LargeLog { limit: 2 * MIB }
            ),
            (
                "code/web/node_modules".into(),
                Category::Developer,
                Reason::InFolder {
                    kind: FolderKind::NodeModules
                }
            ),
        ]
    );
}
