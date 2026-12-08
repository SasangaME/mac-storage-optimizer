//! Path rules: the categories that come from the location of an entry (FR-13 to FR-18).
//!
//! All rules are relative to [`ClassifyOptions::home`]. A rule finds its anchor folder with
//! [`Index::find`], so a rule whose anchor is not in the scan gives no items.
//!
//! The rules select the unit that the user removes: one child of `~/Library/Caches`, one
//! `node_modules` folder, one device backup. The items of one category never overlap, so the
//! total of a category is the sum of its items.
//!
//! The rules for project folders (`node_modules`, Rust `target`, project `.gradle`) examine
//! all folders of the scan, with these exceptions. They do not go into hidden folders, app
//! bundles (`.app`), `~/Library`, or a folder that a rule already selected.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::{Category, ClassifyOptions, FolderKind, Item, Reason};
use crate::index::{EntryId, EntryKind, Index};

/// Browser caches inside `~/Library/Caches`. Each one is one item. The other children of
/// `~/Library/Caches` are app caches.
const BROWSER_CACHES: &[&str] = &[
    "com.apple.Safari",
    "Google/Chrome",
    "BraveSoftware/Brave-Browser",
    "Microsoft Edge",
    "company.thebrowser.Browser", // Arc
];

/// The cache of the sandboxed Safari, outside `~/Library/Caches`.
const SAFARI_CONTAINER_CACHE: &str = "Library/Containers/com.apple.Safari/Data/Library/Caches";

const XCODE_DERIVED_DATA: &str = "Library/Developer/Xcode/DerivedData";
const XCODE_ARCHIVES: &str = "Library/Developer/Xcode/Archives";
const XCODE_DEVICE_SUPPORT: &[&str] = &[
    "Library/Developer/Xcode/iOS DeviceSupport",
    "Library/Developer/Xcode/watchOS DeviceSupport",
    "Library/Developer/Xcode/tvOS DeviceSupport",
    "Library/Developer/Xcode/visionOS DeviceSupport",
];
const SIMULATOR_DEVICES: &str = "Library/Developer/CoreSimulator/Devices";
const GRADLE_USER_CACHE: &str = ".gradle/caches";
const DOCKER_DISKS: &[&str] = &[
    "Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw",
    "Library/Containers/com.docker.docker/Data/vms/0/data/Docker.qcow2",
];

const GRADLE_PROJECT_FILES: &[&str] = &[
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
];

const DOWNLOADS: &str = "Downloads";
/// File extensions of installers and archives in Downloads, in lower case.
const INSTALLER_EXTENSIONS: &[&str] = &["dmg", "pkg", "zip"];

const DEVICE_BACKUPS: &str = "Library/Application Support/MobileSync/Backup";
const LOGS: &str = "Library/Logs";
pub(super) const TRASH: &str = ".Trash";

/// Runs the path rules of the categories in [`ClassifyOptions::categories`].
///
/// The result has no entries of size 0. Its order is the same each time for the same index.
pub fn path_rules(index: &Index, options: &ClassifyOptions) -> Vec<Item> {
    let mut rules = Rules {
        index,
        options,
        out: Vec::new(),
    };
    let enabled = |c| options.categories.contains(c);
    if enabled(Category::Cache) {
        rules.caches();
    }
    if enabled(Category::Developer) {
        rules.developer();
    }
    if enabled(Category::Installer) {
        rules.installers();
    }
    if enabled(Category::DeviceBackup) {
        rules.device_backups();
    }
    if enabled(Category::Log) {
        rules.logs();
    }
    if enabled(Category::Trash) {
        rules.trash();
    }
    rules.out
}

struct Rules<'a> {
    index: &'a Index,
    options: &'a ClassifyOptions,
    out: Vec<Item>,
}

impl Rules<'_> {
    /// The entry at `rel`, relative to the home folder.
    fn find(&self, rel: &str) -> Option<EntryId> {
        self.index.find(&self.options.home.join(rel))
    }

    fn kind(&self, id: EntryId) -> Option<EntryKind> {
        self.index.get(id).map(|e| e.kind())
    }

    fn name(&self, id: EntryId) -> &OsStr {
        self.index.get(id).map_or(OsStr::new(""), |e| e.name())
    }

    fn is_dir(&self, id: EntryId) -> bool {
        self.kind(id) == Some(EntryKind::Dir)
    }

    /// The children of `dir`, in ID order, so that the result does not depend on the order
    /// in which the scanner added them.
    fn children(&self, dir: EntryId) -> Vec<EntryId> {
        let mut children: Vec<_> = self.index.children(dir).collect();
        children.sort_unstable();
        children
    }

    fn has_child_file(&self, dir: EntryId, names: &[&str]) -> bool {
        self.index.children(dir).any(|c| {
            self.kind(c) == Some(EntryKind::File)
                && names.iter().any(|n| self.name(c) == OsStr::new(n))
        })
    }

    fn push(&mut self, id: EntryId, category: Category, reason: Reason) {
        if self.index.get(id).is_some_and(|e| e.size() > 0) {
            self.out.push(Item {
                id,
                category,
                reason,
            });
        }
    }

    fn push_kind(&mut self, id: EntryId, kind: FolderKind) {
        self.push(id, kind.category(), Reason::InFolder { kind });
    }

    /// Each child of the folder at `rel` is one item of `kind`. With `dirs_only`, files in the
    /// folder are not items.
    fn each_child(&mut self, rel: &str, kind: FolderKind, dirs_only: bool) {
        let Some(dir) = self.find(rel) else { return };
        for child in self.children(dir) {
            if !dirs_only || self.is_dir(child) {
                self.push_kind(child, kind);
            }
        }
    }

    /// FR-13.
    fn caches(&mut self) {
        if let Some(dir) = self.find("Library/Caches") {
            self.cache_children(dir, Path::new(""));
        }
        if let Some(id) = self.find(SAFARI_CONTAINER_CACHE) {
            self.push_kind(id, FolderKind::BrowserCache);
        }
    }

    /// A child of the cache folder is a browser cache, or a folder above a browser cache
    /// (such as `Google`), or an app cache. For a folder above a browser cache, its children
    /// get the same test, so that no item contains another item.
    fn cache_children(&mut self, dir: EntryId, rel: &Path) {
        for child in self.children(dir) {
            let rel = rel.join(self.name(child));
            if BROWSER_CACHES.iter().any(|b| Path::new(b) == rel) {
                self.push_kind(child, FolderKind::BrowserCache);
            } else if self.is_dir(child)
                && BROWSER_CACHES
                    .iter()
                    .any(|b| Path::new(b).starts_with(&rel))
            {
                self.cache_children(child, &rel);
            } else {
                self.push_kind(child, FolderKind::AppCache);
            }
        }
    }

    /// FR-14.
    fn developer(&mut self) {
        self.each_child(XCODE_DERIVED_DATA, FolderKind::XcodeDerivedData, false);

        // Archives/<date>/<name>.xcarchive
        if let Some(archives) = self.find(XCODE_ARCHIVES) {
            for day in self.children(archives) {
                for archive in self.children(day) {
                    if self.is_dir(archive) && has_extension(self.name(archive), "xcarchive") {
                        self.push_kind(archive, FolderKind::XcodeArchive);
                    }
                }
            }
        }

        for rel in XCODE_DEVICE_SUPPORT {
            self.each_child(rel, FolderKind::XcodeDeviceSupport, true);
        }
        self.each_child(SIMULATOR_DEVICES, FolderKind::Simulator, true);

        if let Some(id) = self.find(GRADLE_USER_CACHE) {
            self.push_kind(id, FolderKind::Gradle);
        }
        for rel in DOCKER_DISKS {
            if let Some(id) = self.find(rel)
                && self.kind(id) == Some(EntryKind::File)
            {
                self.push_kind(id, FolderKind::DockerDisk);
            }
        }

        self.project_folders();
    }

    /// `node_modules` next to a `package.json`, `target` next to a `Cargo.toml`, and `.gradle`
    /// next to a Gradle build file, anywhere in the scan.
    fn project_folders(&mut self) {
        let library = self.find("Library");
        let mut stack = vec![self.index.root()];
        while let Some(dir) = stack.pop() {
            if !self.is_dir(dir) {
                continue;
            }
            for child in self.children(dir) {
                if !self.is_dir(child) {
                    continue;
                }
                let name = self.name(child).as_bytes();
                let kind = match name {
                    b"node_modules" if self.has_child_file(dir, &["package.json"]) => {
                        Some(FolderKind::NodeModules)
                    }
                    b"target" if self.has_child_file(dir, &["Cargo.toml"]) => {
                        Some(FolderKind::RustTarget)
                    }
                    b".gradle" if self.has_child_file(dir, GRADLE_PROJECT_FILES) => {
                        Some(FolderKind::Gradle)
                    }
                    _ => None,
                };
                if let Some(kind) = kind {
                    self.push_kind(child, kind);
                } else if !name.starts_with(b".")
                    && !has_extension(self.name(child), "app")
                    && Some(child) != library
                {
                    stack.push(child);
                }
            }
        }
    }

    /// FR-15. All files below Downloads, also in subfolders.
    fn installers(&mut self) {
        let Some(downloads) = self.find(DOWNLOADS) else {
            return;
        };
        let mut stack = vec![downloads];
        while let Some(dir) = stack.pop() {
            for child in self.children(dir) {
                match self.kind(child) {
                    Some(EntryKind::Dir) => stack.push(child),
                    Some(EntryKind::File) => {
                        let name = self.name(child);
                        if let Some(&ext) = INSTALLER_EXTENSIONS
                            .iter()
                            .find(|ext| has_extension(name, ext))
                        {
                            self.push(
                                child,
                                Category::Installer,
                                Reason::InstallerInDownloads { ext },
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// FR-16. Each folder in the backup folder is the backup of one device.
    fn device_backups(&mut self) {
        self.each_child(DEVICE_BACKUPS, FolderKind::DeviceBackup, true);
    }

    /// FR-17. Each child of `~/Library/Logs`, and each large `.log` file outside it.
    fn logs(&mut self) {
        let logs = self.find(LOGS);
        if let Some(dir) = logs {
            for child in self.children(dir) {
                self.push_kind(child, FolderKind::Logs);
            }
        }

        let limit = self.options.large_log_limit;
        let index = self.index;
        for (id, entry) in index.iter() {
            if entry.kind() == EntryKind::File
                && entry.size() >= limit
                && has_extension(entry.name(), "log")
                && !logs.is_some_and(|logs| is_below(index, id, logs))
            {
                self.push(id, Category::Log, Reason::LargeLog { limit });
            }
        }
    }

    /// FR-18. The Trash folder is one item.
    fn trash(&mut self) {
        if let Some(id) = self.find(TRASH)
            && self.is_dir(id)
        {
            self.push(id, Category::Trash, Reason::TrashFolder);
        }
    }
}

/// True if the extension of `name` is `ext`. Upper case and lower case are the same.
/// A name that is only the extension, such as `.zip`, has no extension.
pub(crate) fn has_extension(name: &OsStr, ext: &str) -> bool {
    let name = name.as_bytes();
    let ext = ext.as_bytes();
    name.len() > ext.len() + 1
        && name[name.len() - ext.len() - 1] == b'.'
        && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext)
}

/// True if `ancestor` is a parent, grandparent, and so on of `id`.
pub(super) fn is_below(index: &Index, id: EntryId, ancestor: EntryId) -> bool {
    let mut current = index.get(id).and_then(|e| e.parent());
    while let Some(p) = current {
        if p == ancestor {
            return true;
        }
        current = index.get(p).and_then(|e| e.parent());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::CategorySet;
    use crate::index::{EntryMeta, IndexBuilder};
    use std::collections::HashMap;
    use std::path::PathBuf;

    const HOME: &str = "/Users/u";

    fn meta(kind: EntryKind, alloc_size: u64) -> EntryMeta {
        EntryMeta {
            kind,
            alloc_size,
            mtime: 0,
            atime: 0,
        }
    }

    /// An index with root `HOME`. A path that ends with `/` is an empty folder. Each other
    /// path is a file of `size` bytes. Parent folders are made as necessary.
    fn tree(paths: &[(&str, u64)]) -> Index {
        let mut b = IndexBuilder::new(HOME, meta(EntryKind::Dir, 0));
        let mut dirs: HashMap<PathBuf, EntryId> = HashMap::new();
        dirs.insert(PathBuf::new(), b.root());
        for &(path, size) in paths {
            let is_dir = path.ends_with('/');
            let path = Path::new(path.trim_end_matches('/'));
            let mut parent = b.root();
            let mut rel = PathBuf::new();
            let components: Vec<_> = path.iter().collect();
            for (i, name) in components.iter().enumerate() {
                rel.push(name);
                let last = i == components.len() - 1;
                if last && !is_dir {
                    b.push(parent, name, meta(EntryKind::File, size)).unwrap();
                } else {
                    parent = match dirs.get(&rel) {
                        Some(&id) => id,
                        None => {
                            let id = b.push(parent, name, meta(EntryKind::Dir, 0)).unwrap();
                            dirs.insert(rel.clone(), id);
                            id
                        }
                    };
                }
            }
        }
        b.finish()
    }

    fn options(categories: &[Category]) -> ClassifyOptions {
        ClassifyOptions {
            home: HOME.into(),
            categories: categories.iter().copied().collect(),
            ..ClassifyOptions::default()
        }
    }

    /// The items as (path relative to home, category, reason), sorted by path.
    fn run(index: &Index, categories: &[Category]) -> Vec<(String, Category, Reason)> {
        let mut items: Vec<_> = path_rules(index, &options(categories))
            .into_iter()
            .map(|item| {
                let path = index.path(item.id).unwrap();
                let rel = path
                    .strip_prefix(HOME)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                (rel, item.category, item.reason)
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
    }

    fn folder(kind: FolderKind) -> Reason {
        Reason::InFolder { kind }
    }

    #[test]
    fn caches_split_browsers_from_apps() {
        let index = tree(&[
            ("Library/Caches/com.example.app/data", 10),
            ("Library/Caches/loose-file", 1),
            ("Library/Caches/com.apple.Safari/x", 10),
            ("Library/Caches/Google/Chrome/Default/Cache/x", 10),
            ("Library/Caches/Google/Earth/x", 10),
            ("Library/Caches/BraveSoftware/Brave-Browser/x", 10),
            ("Library/Caches/Microsoft Edge/x", 10),
            ("Library/Caches/company.thebrowser.Browser/x", 10),
            ("Library/Caches/empty/", 0),
            (
                "Library/Containers/com.apple.Safari/Data/Library/Caches/x",
                10,
            ),
        ]);
        let app = folder(FolderKind::AppCache);
        let web = folder(FolderKind::BrowserCache);
        let c = Category::Cache;
        assert_eq!(
            run(&index, &[c]),
            [
                ("Library/Caches/BraveSoftware/Brave-Browser".into(), c, web),
                ("Library/Caches/Google/Chrome".into(), c, web),
                ("Library/Caches/Google/Earth".into(), c, app),
                ("Library/Caches/Microsoft Edge".into(), c, web),
                ("Library/Caches/com.apple.Safari".into(), c, web),
                ("Library/Caches/com.example.app".into(), c, app),
                ("Library/Caches/company.thebrowser.Browser".into(), c, web),
                ("Library/Caches/loose-file".into(), c, app),
                (
                    "Library/Containers/com.apple.Safari/Data/Library/Caches".into(),
                    c,
                    web
                ),
            ]
        );
    }

    #[test]
    fn xcode_docker_and_gradle_user_cache() {
        let index = tree(&[
            ("Library/Developer/Xcode/DerivedData/App-abc/x", 10),
            (
                "Library/Developer/Xcode/Archives/2026-01-01/App.xcarchive/x",
                10,
            ),
            ("Library/Developer/Xcode/Archives/2026-01-01/notes.txt", 10),
            ("Library/Developer/Xcode/iOS DeviceSupport/17.0 (21A)/x", 10),
            ("Library/Developer/Xcode/watchOS DeviceSupport/10.0/x", 10),
            (
                "Library/Developer/CoreSimulator/Devices/1234-ABCD/data/x",
                10,
            ),
            (
                "Library/Developer/CoreSimulator/Devices/device_set.plist",
                1,
            ),
            (
                "Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw",
                10,
            ),
            (".gradle/caches/x", 10),
            (".gradle/wrapper/x", 10),
        ]);
        let d = Category::Developer;
        assert_eq!(
            run(&index, &[d]),
            [
                (".gradle/caches".into(), d, folder(FolderKind::Gradle)),
                (
                    "Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw".into(),
                    d,
                    folder(FolderKind::DockerDisk)
                ),
                (
                    "Library/Developer/CoreSimulator/Devices/1234-ABCD".into(),
                    d,
                    folder(FolderKind::Simulator)
                ),
                (
                    "Library/Developer/Xcode/Archives/2026-01-01/App.xcarchive".into(),
                    d,
                    folder(FolderKind::XcodeArchive)
                ),
                (
                    "Library/Developer/Xcode/DerivedData/App-abc".into(),
                    d,
                    folder(FolderKind::XcodeDerivedData)
                ),
                (
                    "Library/Developer/Xcode/iOS DeviceSupport/17.0 (21A)".into(),
                    d,
                    folder(FolderKind::XcodeDeviceSupport)
                ),
                (
                    "Library/Developer/Xcode/watchOS DeviceSupport/10.0".into(),
                    d,
                    folder(FolderKind::XcodeDeviceSupport)
                ),
            ]
        );
    }

    #[test]
    fn project_folders_need_their_project_file() {
        let index = tree(&[
            ("code/web/package.json", 1),
            ("code/web/node_modules/a/node_modules/b/x", 10),
            ("code/web/node_modules/a/package.json", 1),
            ("code/no-package/node_modules/x", 10),
            ("code/rust/Cargo.toml", 1),
            ("code/rust/target/debug/x", 10),
            ("code/not-rust/target/x", 10),
            ("code/android/build.gradle.kts", 1),
            ("code/android/.gradle/x", 10),
            ("code/android/app/build.gradle", 1),
            ("code/android/app/.gradle/x", 10),
        ]);
        let d = Category::Developer;
        assert_eq!(
            run(&index, &[d]),
            [
                ("code/android/.gradle".into(), d, folder(FolderKind::Gradle)),
                (
                    "code/android/app/.gradle".into(),
                    d,
                    folder(FolderKind::Gradle)
                ),
                ("code/rust/target".into(), d, folder(FolderKind::RustTarget)),
                (
                    "code/web/node_modules".into(),
                    d,
                    folder(FolderKind::NodeModules)
                ),
            ]
        );
    }

    #[test]
    fn project_walk_skips_hidden_bundles_and_library() {
        let index = tree(&[
            (".vscode/extensions/ext/package.json", 1),
            (".vscode/extensions/ext/node_modules/x", 10),
            ("Apps/Editor.app/Contents/Resources/app/package.json", 1),
            ("Apps/Editor.app/Contents/Resources/app/node_modules/x", 10),
            ("Library/Application Support/x/package.json", 1),
            ("Library/Application Support/x/node_modules/y", 10),
            ("code/web/package.json", 1),
            ("code/web/node_modules/x", 10),
        ]);
        let found: Vec<_> = run(&index, &[Category::Developer])
            .into_iter()
            .map(|(p, ..)| p)
            .collect();
        assert_eq!(found, ["code/web/node_modules"]);
    }

    #[test]
    fn installers_in_downloads() {
        let index = tree(&[
            ("Downloads/App.dmg", 10),
            ("Downloads/Tool.PKG", 10),
            ("Downloads/old/archive.zip", 10),
            ("Downloads/photo.jpg", 10),
            ("Downloads/.zip", 10),
            ("Downloads/folder.zip/x", 10),
            ("Desktop/other.dmg", 10),
        ]);
        let i = Category::Installer;
        let r = |ext| Reason::InstallerInDownloads { ext };
        assert_eq!(
            run(&index, &[i]),
            [
                ("Downloads/App.dmg".into(), i, r("dmg")),
                ("Downloads/Tool.PKG".into(), i, r("pkg")),
                ("Downloads/old/archive.zip".into(), i, r("zip")),
            ]
        );
    }

    #[test]
    fn device_backups_are_one_item_each() {
        let index = tree(&[
            (
                "Library/Application Support/MobileSync/Backup/00008-AAA/x",
                10,
            ),
            (
                "Library/Application Support/MobileSync/Backup/00008-BBB/x",
                10,
            ),
            ("Library/Application Support/MobileSync/Backup/.DS_Store", 1),
        ]);
        let b = Category::DeviceBackup;
        let r = folder(FolderKind::DeviceBackup);
        assert_eq!(
            run(&index, &[b]),
            [
                (
                    "Library/Application Support/MobileSync/Backup/00008-AAA".into(),
                    b,
                    r
                ),
                (
                    "Library/Application Support/MobileSync/Backup/00008-BBB".into(),
                    b,
                    r
                ),
            ]
        );
    }

    #[test]
    fn logs_folder_and_large_log_files() {
        let limit = super::super::DEFAULT_LARGE_LOG_LIMIT;
        let index = tree(&[
            ("Library/Logs/App/x.log", limit * 2),
            ("Library/Logs/DiagnosticReports/x.ips", 10),
            ("code/server/debug.log", limit),
            ("code/server/SMALL.LOG", limit - 1),
            ("code/server/huge.txt", limit * 2),
        ]);
        let l = Category::Log;
        assert_eq!(
            run(&index, &[l]),
            [
                ("Library/Logs/App".into(), l, folder(FolderKind::Logs)),
                (
                    "Library/Logs/DiagnosticReports".into(),
                    l,
                    folder(FolderKind::Logs)
                ),
                (
                    "code/server/debug.log".into(),
                    l,
                    Reason::LargeLog { limit }
                ),
            ]
        );
    }

    #[test]
    fn trash_is_one_item_when_not_empty() {
        let index = tree(&[(".Trash/old.mov", 10)]);
        assert_eq!(
            run(&index, &[Category::Trash]),
            [(".Trash".into(), Category::Trash, Reason::TrashFolder)]
        );
        let empty = tree(&[(".Trash/", 0)]);
        assert_eq!(run(&empty, &[Category::Trash]), []);
    }

    #[test]
    fn only_selected_categories_run() {
        let index = tree(&[
            ("Library/Caches/app/x", 10),
            ("Downloads/a.dmg", 10),
            (".Trash/x", 10),
        ]);
        assert_eq!(run(&index, &[]), []);
        let cats: Vec<_> = run(&index, &[Category::Installer, Category::Trash])
            .into_iter()
            .map(|(_, c, _)| c)
            .collect();
        assert_eq!(cats, [Category::Trash, Category::Installer]);

        let all = path_rules(
            &index,
            &ClassifyOptions {
                home: HOME.into(),
                categories: CategorySet::all(),
                ..ClassifyOptions::default()
            },
        );
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn scan_outside_home_still_finds_projects() {
        // The scan root is not the home folder: the home rules find no anchor, but the
        // project walk works anywhere.
        let mut b = IndexBuilder::new("/Volumes/Work", meta(EntryKind::Dir, 0));
        let p = b
            .push(b.root(), OsStr::new("proj"), meta(EntryKind::Dir, 0))
            .unwrap();
        b.push(p, OsStr::new("Cargo.toml"), meta(EntryKind::File, 1))
            .unwrap();
        let t = b
            .push(p, OsStr::new("target"), meta(EntryKind::Dir, 10))
            .unwrap();
        let index = b.finish();
        let items = path_rules(&index, &options(&Category::ALL));
        assert_eq!(
            items,
            [Item {
                id: t,
                category: Category::Developer,
                reason: folder(FolderKind::RustTarget)
            }]
        );
    }

    #[test]
    fn extension_test() {
        let ext = |n: &str, e| has_extension(OsStr::new(n), e);
        assert!(ext("a.dmg", "dmg"));
        assert!(ext("A.DMG", "dmg"));
        assert!(!ext(".dmg", "dmg"));
        assert!(!ext("dmg", "dmg"));
        assert!(!ext("a.xdmg", "dmg"));
        assert!(!ext("a.dmg.part", "dmg"));
    }
}
