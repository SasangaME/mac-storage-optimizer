//! Puts the entries of an [`Index`](crate::index::Index) into categories.
//!
//! The result is a list of [`Item`]s. An item is one entry of the index: a file or a folder.
//! Rules for known paths select a whole folder (for example one `node_modules` folder), because
//! the user removes it as one unit. Rules for size and age select files.
//!
//! One entry can be in more than one category. For example, a 2 GB `.dmg` file in Downloads
//! that is 3 years old is a large file, an old file, and an installer. Each (entry, category)
//! pair is a separate item.
//!
//! A [`Reason`] is data, not text. Its [`Display`](fmt::Display) gives a short English text.
//! The UI and the AI can use the data to make their own text.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::index::EntryId;
use crate::units::{format_date, format_size};

mod files;
mod paths;

pub use files::file_rules;
pub(crate) use paths::has_extension;
pub use paths::path_rules;

/// Runs all rules of the categories in [`ClassifyOptions::categories`]: the path rules
/// ([`path_rules`]), then the size and age rules ([`file_rules`]).
///
/// One entry can be in more than one category. The duplicate finder is a separate step,
/// because it reads the contents of files.
pub fn classify(index: &crate::index::Index, options: &ClassifyOptions) -> Vec<Item> {
    let mut items = path_rules(index, options);
    items.extend(file_rules(index, options));
    items
}

/// The items of [`Category::Duplicate`] for the groups of the duplicate finder, if
/// [`ClassifyOptions::categories`] contains it.
///
/// Each file of a group is an item, except the first file: the copy to keep by default.
/// [`Reason::SameContentsAs`] gives the position of the group in `groups`.
pub fn duplicate_items(
    groups: &[crate::duplicates::DuplicateGroup],
    options: &ClassifyOptions,
) -> Vec<Item> {
    if !options.categories.contains(Category::Duplicate) {
        return Vec::new();
    }
    groups
        .iter()
        .enumerate()
        .flat_map(|(group, g)| {
            let copies = g.files.len();
            g.files.iter().skip(1).map(move |&id| Item {
                id,
                category: Category::Duplicate,
                reason: Reason::SameContentsAs { group, copies },
            })
        })
        .collect()
}

/// Default for [`ClassifyOptions::large_limit`]: 500 MB, in decimal units as Finder.
pub const DEFAULT_LARGE_LIMIT: u64 = 500_000_000;
/// Default for [`ClassifyOptions::age_limit_days`]: 1 year.
pub const DEFAULT_AGE_LIMIT_DAYS: u32 = 365;
/// Default for [`ClassifyOptions::old_min_size`]: 1 MB.
pub const DEFAULT_OLD_MIN_SIZE: u64 = 1_000_000;
/// Default for [`ClassifyOptions::large_log_limit`]: 100 MB.
pub const DEFAULT_LARGE_LOG_LIMIT: u64 = 100_000_000;

/// A category of items that the user can examine and remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Category {
    /// Files that use much space on the disk.
    Large,
    /// Files that the user did not open or change for a long time.
    Old,
    /// Files that have the same contents as other files.
    Duplicate,
    /// Caches that apps and web browsers make again.
    Cache,
    /// Build output and data of developer tools.
    Developer,
    /// Installers and archives in the Downloads folder.
    Installer,
    /// iPhone and iPad backups.
    DeviceBackup,
    /// Log folders and large log files.
    Log,
    /// The Trash.
    Trash,
}

impl Category {
    /// All categories, in the order the UI shows them.
    pub const ALL: [Category; 9] = [
        Category::Large,
        Category::Old,
        Category::Duplicate,
        Category::Cache,
        Category::Developer,
        Category::Installer,
        Category::DeviceBackup,
        Category::Log,
        Category::Trash,
    ];

    /// A short, stable name for command-line options and settings files, for example
    /// `device-backup`. [`FromStr`] reads it.
    pub fn name(self) -> &'static str {
        match self {
            Category::Large => "large",
            Category::Old => "old",
            Category::Duplicate => "duplicate",
            Category::Cache => "cache",
            Category::Developer => "developer",
            Category::Installer => "installer",
            Category::DeviceBackup => "device-backup",
            Category::Log => "log",
            Category::Trash => "trash",
        }
    }

    /// The title that the UI shows, for example "Device backups".
    pub fn title(self) -> &'static str {
        match self {
            Category::Large => "Large files",
            Category::Old => "Old files",
            Category::Duplicate => "Duplicates",
            Category::Cache => "Caches",
            Category::Developer => "Developer files",
            Category::Installer => "Downloads and installers",
            Category::DeviceBackup => "Device backups",
            Category::Log => "Logs",
            Category::Trash => "Trash",
        }
    }

    fn bit(self) -> u16 {
        1 << self as u8
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown category {0:?}")]
pub struct UnknownCategory(pub String);

impl FromStr for Category {
    type Err = UnknownCategory;

    /// Reads a [`name`](Category::name). Upper case and lower case are the same.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Category::ALL
            .into_iter()
            .find(|c| c.name().eq_ignore_ascii_case(s))
            .ok_or_else(|| UnknownCategory(s.to_owned()))
    }
}

/// A set of categories, for example the categories whose rules run.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CategorySet(u16);

impl CategorySet {
    pub const fn empty() -> Self {
        Self(0)
    }

    pub fn all() -> Self {
        Category::ALL.into_iter().collect()
    }

    pub fn contains(self, category: Category) -> bool {
        self.0 & category.bit() != 0
    }

    pub fn insert(&mut self, category: Category) {
        self.0 |= category.bit();
    }

    pub fn remove(&mut self, category: Category) {
        self.0 &= !category.bit();
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    /// The categories in the set, in the order of [`Category::ALL`].
    pub fn iter(self) -> impl Iterator<Item = Category> {
        Category::ALL.into_iter().filter(move |&c| self.contains(c))
    }
}

/// All categories.
impl Default for CategorySet {
    fn default() -> Self {
        Self::all()
    }
}

impl FromIterator<Category> for CategorySet {
    fn from_iter<I: IntoIterator<Item = Category>>(iter: I) -> Self {
        let mut set = Self::empty();
        for c in iter {
            set.insert(c);
        }
        set
    }
}

impl fmt::Debug for CategorySet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// The type of a known folder (or file) that a path rule selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FolderKind {
    /// A child of `~/Library/Caches`.
    AppCache,
    /// A cache folder of Chrome, Brave, Edge, Arc, or Safari.
    BrowserCache,
    XcodeDerivedData,
    XcodeArchive,
    XcodeDeviceSupport,
    /// One device of the iOS Simulator.
    Simulator,
    NodeModules,
    /// A Rust `target` folder next to a `Cargo.toml`.
    RustTarget,
    /// `~/.gradle/caches` or a project `.gradle` folder.
    Gradle,
    /// The Docker Desktop disk image (a file).
    DockerDisk,
    /// One iPhone or iPad backup.
    DeviceBackup,
    /// A child of `~/Library/Logs`.
    Logs,
}

impl FolderKind {
    /// The category of the items of this kind.
    pub fn category(self) -> Category {
        match self {
            FolderKind::AppCache | FolderKind::BrowserCache => Category::Cache,
            FolderKind::XcodeDerivedData
            | FolderKind::XcodeArchive
            | FolderKind::XcodeDeviceSupport
            | FolderKind::Simulator
            | FolderKind::NodeModules
            | FolderKind::RustTarget
            | FolderKind::Gradle
            | FolderKind::DockerDisk => Category::Developer,
            FolderKind::DeviceBackup => Category::DeviceBackup,
            FolderKind::Logs => Category::Log,
        }
    }

    fn describe(self) -> &'static str {
        match self {
            FolderKind::AppCache => "App cache. The app makes it again when necessary.",
            FolderKind::BrowserCache => "Web browser cache. The browser makes it again.",
            FolderKind::XcodeDerivedData => "Xcode build data. Xcode makes it again.",
            FolderKind::XcodeArchive => {
                "Xcode archive of an app build. Keep it if you need its debug symbols."
            }
            FolderKind::XcodeDeviceSupport => {
                "Xcode data for one iOS version. Xcode makes it again when you connect a device."
            }
            FolderKind::Simulator => "iOS Simulator device. Examine it before you remove it.",
            FolderKind::NodeModules => "npm packages. \"npm install\" installs them again.",
            FolderKind::RustTarget => "Rust build output. \"cargo build\" makes it again.",
            FolderKind::Gradle => "Gradle cache. Gradle downloads it again.",
            FolderKind::DockerDisk => {
                "Docker disk image. It contains all Docker images, containers, and volumes."
            }
            FolderKind::DeviceBackup => "iPhone or iPad backup.",
            FolderKind::Logs => "App logs.",
        }
    }
}

/// Why an entry is in its category. The values are data; [`Display`](fmt::Display) gives a
/// short English text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// The file uses `limit` bytes or more on the disk.
    LargerThan { limit: u64 },
    /// `newest` is the newer of the date of last change and the date of last access,
    /// in Unix seconds. It is older than `limit_days`.
    NotUsedSince { newest: i64, limit_days: u32 },
    /// The file is in duplicate group `group`, which has `copies` files.
    SameContentsAs { group: usize, copies: usize },
    /// A known folder or file.
    InFolder { kind: FolderKind },
    /// `ext` is the file extension in lower case, without the dot.
    InstallerInDownloads { ext: &'static str },
    /// A `.log` file of `limit` bytes or more.
    LargeLog { limit: u64 },
    /// The entry is the Trash folder.
    TrashFolder,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Reason::LargerThan { limit } => write!(f, "Larger than {}.", format_size(limit)),
            Reason::NotUsedSince { newest, .. } => {
                write!(f, "Not opened or changed since {}.", format_date(newest))
            }
            Reason::SameContentsAs { copies, .. } => {
                write!(f, "One of {copies} files with the same contents.")
            }
            Reason::InFolder { kind } => f.write_str(kind.describe()),
            Reason::InstallerInDownloads { ext } => write!(
                f,
                "Installer or archive (.{ext}) in Downloads. You can download it again."
            ),
            Reason::LargeLog { limit } => {
                write!(f, "Log file larger than {}.", format_size(limit))
            }
            Reason::TrashFolder => f.write_str("Files in the Trash."),
        }
    }
}

/// One entry of the index in one category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Item {
    /// A file or a folder of the index.
    pub id: EntryId,
    pub category: Category,
    pub reason: Reason,
}

/// Settings for the classifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifyOptions {
    /// The home folder. All path rules are relative to it. Tests give a temporary folder.
    pub home: PathBuf,
    /// A file of this many bytes on the disk, or more, is large.
    pub large_limit: u64,
    /// A file is old if its date of last change and its date of last access are both
    /// more than this many days before `now`.
    pub age_limit_days: u32,
    /// Files smaller than this are never old, so that the list stays useful.
    pub old_min_size: u64,
    /// A `.log` file of this many bytes, or more, is a large log.
    pub large_log_limit: u64,
    /// The time of the classification, in Unix seconds. A field, so that tests are stable.
    pub now: i64,
    /// The categories whose rules run.
    pub categories: CategorySet,
}

impl Default for ClassifyOptions {
    /// The defaults of the requirements. `home` is the home folder of the user (empty if it is
    /// not known) and `now` is the current time.
    fn default() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        Self {
            home: std::env::home_dir().unwrap_or_default(),
            large_limit: DEFAULT_LARGE_LIMIT,
            age_limit_days: DEFAULT_AGE_LIMIT_DAYS,
            old_min_size: DEFAULT_OLD_MIN_SIZE,
            large_log_limit: DEFAULT_LARGE_LOG_LIMIT,
            now,
            categories: CategorySet::all(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_names_round_trip() {
        for c in Category::ALL {
            assert_eq!(c.name().parse::<Category>(), Ok(c));
            assert_eq!(c.name().to_uppercase().parse::<Category>(), Ok(c));
        }
        assert_eq!(
            "photos".parse::<Category>(),
            Err(UnknownCategory("photos".into()))
        );
    }

    #[test]
    fn category_all_is_complete_and_ordered() {
        for (i, c) in Category::ALL.into_iter().enumerate() {
            assert_eq!(c as usize, i);
        }
        assert!(Category::ALL.len() <= u16::BITS as usize);
    }

    #[test]
    fn category_set() {
        let mut set = CategorySet::empty();
        assert!(set.is_empty());
        set.insert(Category::Trash);
        set.insert(Category::Large);
        set.insert(Category::Large);
        assert_eq!(set.len(), 2);
        assert!(set.contains(Category::Large) && set.contains(Category::Trash));
        assert!(!set.contains(Category::Old));
        assert_eq!(
            set.iter().collect::<Vec<_>>(),
            [Category::Large, Category::Trash]
        );
        set.remove(Category::Large);
        assert_eq!(set.iter().collect::<Vec<_>>(), [Category::Trash]);

        assert_eq!(CategorySet::all().len(), Category::ALL.len());
        assert_eq!(CategorySet::default(), CategorySet::all());
        assert_eq!(format!("{set:?}"), "{Trash}");
    }

    #[test]
    fn folder_kinds_have_their_category() {
        assert_eq!(FolderKind::AppCache.category(), Category::Cache);
        assert_eq!(FolderKind::NodeModules.category(), Category::Developer);
        assert_eq!(FolderKind::DockerDisk.category(), Category::Developer);
        assert_eq!(FolderKind::DeviceBackup.category(), Category::DeviceBackup);
        assert_eq!(FolderKind::Logs.category(), Category::Log);
    }

    #[test]
    fn reason_texts() {
        let text = |r: Reason| r.to_string();
        assert_eq!(
            text(Reason::LargerThan { limit: 500_000_000 }),
            "Larger than 500.0 MB."
        );
        assert_eq!(
            text(Reason::NotUsedSince {
                newest: 1_709_251_200,
                limit_days: 365
            }),
            "Not opened or changed since 2024-03-01."
        );
        assert_eq!(
            text(Reason::SameContentsAs {
                group: 0,
                copies: 3
            }),
            "One of 3 files with the same contents."
        );
        assert_eq!(
            text(Reason::InFolder {
                kind: FolderKind::XcodeDerivedData
            }),
            "Xcode build data. Xcode makes it again."
        );
        assert_eq!(
            text(Reason::InstallerInDownloads { ext: "dmg" }),
            "Installer or archive (.dmg) in Downloads. You can download it again."
        );
        assert_eq!(
            text(Reason::LargeLog { limit: 100_000_000 }),
            "Log file larger than 100.0 MB."
        );
        assert_eq!(text(Reason::TrashFolder), "Files in the Trash.");
    }

    #[test]
    fn default_options_follow_the_requirements() {
        let o = ClassifyOptions::default();
        assert_eq!(o.large_limit, 500_000_000);
        assert_eq!(o.age_limit_days, 365);
        assert_eq!(o.large_log_limit, 100_000_000);
        assert_eq!(o.categories, CategorySet::all());
        assert!(o.now > 1_700_000_000);
    }
}
