//! The M3 milestone tests:
//!
//! 1. The cleaner never removes a protected path, even if the user selects it (FR-33).
//! 2. Dry Run does not change the disk (FR-34).
//!
//! Each built-in rule is tried with these forms of its path: the path itself, a trailing `/`,
//! a trailing `/.`, other case, a `..` component, a parent folder, and (for a tree rule) a file
//! inside it. A symbolic link to the path is accepted, but only the link is removed.
//!
//! The home rules use a fake home folder, and `plan` and `execute` run on them. The system
//! rules use the real system paths, but only with `plan`, which never changes the disk.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};

use common::{MIB, Snapshot, snapshot, temp, write_file};
use mso_core::cleaner::trash::FolderTrash;
use mso_core::cleaner::{
    CleanIssue, CleanRequest, CleanerOptions, Confirmation, Method, Plan, PlanRefusal, PlannedItem,
    empty_trash_plan, execute, plan,
};
use mso_core::index::EntryKind;
use mso_core::protected::Scope;
use mso_core::scanner::CancelToken;

/// A temporary folder with a fake home, a fake Trash folder, and a folder for links.
struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    links: PathBuf,
    options: CleanerOptions,
    trash: FolderTrash,
}

impl Setup {
    fn new() -> Self {
        let (dir, root) = temp();
        let home = root.join("home");
        let links = root.join("links");
        let bin = root.join("bin");
        for d in [&home, &links, &bin] {
            fs::create_dir_all(d).unwrap();
        }
        let mut options = CleanerOptions::for_home(&home);
        options.allow_permanent = true;
        let s = Self {
            _dir: dir,
            root,
            home,
            links,
            options,
            trash: FolderTrash::new(bin),
        };
        // Each home rule is a real folder with a file in it.
        for (rule, _) in s.home_rules() {
            fs::create_dir_all(&rule).unwrap();
            write_file(&rule.join("keep"), MIB);
        }
        s
    }

    /// The home rules: the paths below the fake home, and the home itself.
    fn home_rules(&self) -> Vec<(PathBuf, Scope)> {
        rules(&self.options)
            .into_iter()
            .filter(|(p, _)| p.starts_with(&self.home))
            .collect()
    }

    fn plan(&self, paths: Vec<PathBuf>, method: Method) -> Plan {
        plan(
            &CleanRequest { paths, method },
            &self.options,
            &CancelToken::new(),
        )
    }
}

/// The rules of `options`, each one time, as paths.
fn rules(options: &CleanerOptions) -> Vec<(PathBuf, Scope)> {
    let unique: BTreeSet<(String, bool)> = options
        .protected
        .rules()
        .map(|(p, s)| (p.to_owned(), s == Scope::Tree))
        .collect();
    unique
        .into_iter()
        .map(|(p, tree)| {
            let scope = if tree { Scope::Tree } else { Scope::Exact };
            (PathBuf::from(p), scope)
        })
        .collect()
}

/// The forms of `rule` that the cleaner must refuse.
fn forms(rule: &Path, scope: Scope) -> Vec<PathBuf> {
    // `/Users/*` and `/Volumes/*` match any name.
    let rule = PathBuf::from(rule.to_str().unwrap().replace('*', "someone"));
    let text = rule.to_str().unwrap();
    let mut out = vec![rule.clone()];
    if rule != Path::new("/") {
        out.push(PathBuf::from(format!("{text}/")));
        out.push(PathBuf::from(format!("{text}/.")));
        let name = rule.file_name().unwrap();
        // Other case in the last name only, so that the parent folder exists.
        let upper = name.to_str().unwrap().to_uppercase();
        let lower = name.to_str().unwrap().to_lowercase();
        for other in [upper, lower] {
            if other != name.to_str().unwrap() {
                out.push(rule.with_file_name(other));
            }
        }
        out.push(rule.join("..").join(name));
        out.push(rule.parent().unwrap().to_path_buf());
    }
    if scope == Scope::Tree {
        out.push(rule.join("keep"));
        out.push(rule.join("a/b/c"));
    }
    out
}

fn assert_refused(plan: &Plan, path: &Path) {
    assert!(
        plan.items.is_empty(),
        "{path:?} must be refused: {:#?}",
        plan.items
    );
    assert_eq!(plan.files, 0, "{path:?}");
    assert_eq!(plan.bytes, 0, "{path:?}");
    match plan.refused.as_slice() {
        [(p, PlanRefusal::Protected(_))] if p == path => {}
        other => panic!("{path:?} is not refused as protected: {other:#?}"),
    }
}

/// The state of the files below `root`, without the removal log folder. A folder records
/// only its kind, mode, and inode, because its size and date change when an item in it is
/// removed.
fn files_below(root: &Path, options: &CleanerOptions) -> Snapshot {
    let log_folder = options.log_path.parent().unwrap().parent().unwrap();
    let mut out = snapshot(root);
    out.retain(|p, _| !p.starts_with(log_folder));
    for (is_dir, len, _, _, mtime, nsec) in out.values_mut() {
        if *is_dir {
            (*len, *mtime, *nsec) = (0, 0, 0);
        }
    }
    out
}

fn confirm(p: &Plan) -> Confirmation {
    Confirmation {
        files: p.files,
        bytes: p.bytes,
    }
}

#[test]
fn each_form_of_each_home_rule_is_refused() {
    let s = Setup::new();
    let rules = s.home_rules();
    assert!(rules.len() >= 20, "{rules:#?}");
    let mut tried = 0;
    for (rule, scope) in &rules {
        for path in forms(rule, *scope) {
            for method in [Method::Trash, Method::Permanent] {
                assert_refused(&s.plan(vec![path.clone()], method), &path);
            }
            tried += 1;
        }
    }
    assert!(tried >= 6 * rules.len());
}

#[test]
fn each_form_of_each_system_rule_is_refused() {
    let s = Setup::new();
    let system: Vec<_> = rules(&s.options)
        .into_iter()
        .filter(|(p, _)| !p.starts_with(&s.home))
        .collect();
    assert!(system.len() >= 20, "{system:#?}");
    for (rule, scope) in &system {
        for path in forms(rule, *scope) {
            assert_refused(&s.plan(vec![path.clone()], Method::Permanent), &path);
        }
    }
    // The firmlinked data volume is below `/System`.
    for path in ["/System/Volumes/Data", "/System/Volumes/Data/Users"] {
        let path = PathBuf::from(path);
        assert_refused(&s.plan(vec![path.clone()], Method::Permanent), &path);
    }
}

#[test]
fn a_link_to_a_protected_path_removes_only_the_link() {
    let s = Setup::new();
    let mut targets: Vec<PathBuf> = s.home_rules().into_iter().map(|(p, _)| p).collect();
    // Real system paths. Only the links are removed.
    targets.extend(["/System", "/usr", "/Library", "/private/etc"].map(PathBuf::from));
    let mut links = Vec::new();
    for (n, target) in targets.iter().enumerate() {
        let link = s.links.join(format!("link{n}"));
        symlink(target, &link).unwrap();
        links.push(link);
    }
    let before = files_below(&s.home, &s.options);

    for method in [Method::Trash, Method::Permanent] {
        let p = s.plan(links.clone(), method);
        assert!(p.refused.is_empty(), "{:#?}", p.refused);
        assert_eq!(p.items.len(), links.len());
        for (item, link) in p.items.iter().zip(&links) {
            assert_eq!(&item.path, link);
            assert_eq!(item.kind, EntryKind::Symlink);
        }
        let report = execute(
            &p,
            confirm(&p),
            Some(p.confirm_permanent()),
            &s.options,
            &s.trash,
            &CancelToken::new(),
            None,
        )
        .unwrap();
        assert!(report.failed.is_empty(), "{:#?}", report.failed);
        assert_eq!(report.removed.len(), links.len());
        for link in &links {
            assert!(fs::symlink_metadata(link).is_err(), "{link:?}");
        }
        for target in &targets {
            assert!(target.is_dir(), "{target:?}");
        }
        assert_eq!(files_below(&s.home, &s.options), before);

        // Make the links again for the second method.
        for (link, target) in links.iter().zip(&targets) {
            symlink(target, link).unwrap();
        }
    }
}

#[test]
fn a_request_with_all_forms_removes_nothing_protected() {
    let s = Setup::new();
    let mut paths = Vec::new();
    for (rule, scope) in s.home_rules() {
        paths.extend(forms(&rule, scope));
    }
    // One path that can be removed, so that `execute` runs.
    let junk = s.home.join("Downloads/junk.bin");
    write_file(&junk, MIB);
    paths.push(junk.clone());
    let before = files_below(&s.home, &s.options);

    let p = s.plan(paths, Method::Permanent);
    assert_eq!(p.items.len(), 1, "{:#?}", p.items);
    assert_eq!(p.items[0].path, junk);
    let report = execute(
        &p,
        confirm(&p),
        Some(p.confirm_permanent()),
        &s.options,
        &s.trash,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert_eq!(report.removed.len(), 1);
    assert!(report.failed.is_empty(), "{:#?}", report.failed);

    let mut expected = before;
    expected.remove(&junk);
    assert_eq!(files_below(&s.home, &s.options), expected);
}

/// `Plan` is a public struct. A front end with a bug can put any path in it. `execute` must
/// do the check again.
#[test]
fn execute_refuses_protected_paths_in_a_plan_made_by_hand() {
    let s = Setup::new();
    let mut items = Vec::new();
    for (rule, scope) in s.home_rules() {
        for path in forms(&rule, scope) {
            // Only forms that exist: `execute` needs the device and the inode.
            let Ok(md) = fs::symlink_metadata(&path) else {
                continue;
            };
            let kind = if md.is_dir() {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            items.push(PlannedItem {
                path,
                kind,
                files: 1,
                bytes: 0,
                dev: md.dev(),
                ino: md.ino(),
            });
        }
    }
    assert!(items.len() >= 3 * s.home_rules().len(), "{}", items.len());
    let before = files_below(&s.root, &s.options);

    for (method, empty_trash) in [
        (Method::Trash, false),
        (Method::Permanent, false),
        (Method::Permanent, true),
    ] {
        let p = Plan {
            method,
            items: items.clone(),
            refused: Vec::new(),
            issues: Vec::new(),
            files: items.len() as u64,
            bytes: 0,
            cancelled: false,
            empty_trash,
        };
        let report = execute(
            &p,
            confirm(&p),
            Some(p.confirm_permanent()),
            &s.options,
            &s.trash,
            &CancelToken::new(),
            None,
        )
        .unwrap();
        assert!(report.removed.is_empty(), "{:#?}", report.removed);
        assert_eq!(report.failed.len(), items.len());
        for (path, issue) in &report.failed {
            assert!(
                matches!(issue, CleanIssue::Protected(_)),
                "{path:?}: {issue:?}"
            );
        }
    }
    // The removal log has a line for each refused item, so it is not compared.
    assert_eq!(files_below(&s.root, &s.options), before);
}

#[test]
fn dry_run_does_not_change_the_disk() {
    let s = Setup::new();
    let h = &s.home;
    fs::create_dir_all(h.join("Library/Caches/app/sub")).unwrap();
    write_file(&h.join("Library/Caches/app/a"), MIB);
    write_file(&h.join("Library/Caches/app/sub/b"), 2 * MIB);
    write_file(&h.join("Downloads/setup.dmg"), MIB);
    fs::hard_link(h.join("Downloads/setup.dmg"), h.join("Downloads/hard")).unwrap();
    symlink(h.join("Documents"), h.join("Downloads/to-docs")).unwrap();
    fs::create_dir_all(h.join(".Trash/old")).unwrap();
    write_file(&h.join(".Trash/old/x"), MIB);
    write_file(&h.join(".Trash/y"), MIB);

    let paths = vec![
        h.join("Library/Caches/app"),
        h.join("Downloads/setup.dmg"),
        h.join("Downloads/hard"),
        h.join("Downloads/to-docs"),
        h.join("Documents"),
        h.join("Library/Keychains/keep"),
        h.join("missing"),
    ];
    let before = snapshot(&s.root);
    let trash_before = fs::read_dir(s.trash.folder()).unwrap().count();

    let plans = [
        s.plan(paths.clone(), Method::Trash),
        s.plan(paths, Method::Permanent),
        empty_trash_plan(&s.options, &CancelToken::new()),
    ];
    for p in &plans {
        assert!(!p.items.is_empty());
        assert!(p.bytes > 0);
    }
    // `old`, `y`, and the `keep` file of the setup.
    assert_eq!(plans[2].items.len(), 3);

    assert_eq!(snapshot(&s.root), before);
    assert!(!s.options.log_path.exists(), "Dry Run writes no log");
    assert_eq!(
        fs::read_dir(s.trash.folder()).unwrap().count(),
        trash_before
    );
}
