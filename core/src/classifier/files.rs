//! Size and age rules: large files (FR-10) and old files (FR-11).
//!
//! These rules select regular files only, never folders. They use the size that the index
//! gives: the space that the removal of the file frees. Thus a second hard link or an APFS
//! clone is not large.
//!
//! Files in the Trash (`~/.Trash`) are not large or old. The Trash category contains them.

use super::paths::is_below;
use super::{Category, ClassifyOptions, Item, Reason};
use crate::index::{EntryKind, Index};

const SECONDS_PER_DAY: i64 = 86_400;

/// Runs the rules of [`Category::Large`] and [`Category::Old`], if
/// [`ClassifyOptions::categories`] contains them.
///
/// - A file is large if its size is [`large_limit`](ClassifyOptions::large_limit) or more.
/// - A file is old if its date of last change and its date of last access are both more than
///   [`age_limit_days`](ClassifyOptions::age_limit_days) before
///   [`now`](ClassifyOptions::now). A file at exactly the limit is not old. A file smaller than
///   [`old_min_size`](ClassifyOptions::old_min_size) is never old.
///
/// The items are in index order. For one file, the large item comes before the old item.
pub fn file_rules(index: &Index, options: &ClassifyOptions) -> Vec<Item> {
    let large = options.categories.contains(Category::Large);
    let old = options.categories.contains(Category::Old);
    if !large && !old {
        return Vec::new();
    }

    let large_limit = options.large_limit;
    let limit_days = options.age_limit_days;
    let cutoff = options
        .now
        .saturating_sub(i64::from(limit_days) * SECONDS_PER_DAY);
    let trash = index.find(&options.home.join(super::paths::TRASH));
    let in_trash = |id| trash.is_some_and(|t| is_below(index, id, t));

    let mut out = Vec::new();
    for (id, entry) in index.iter() {
        if entry.kind() != EntryKind::File {
            continue;
        }
        let size = entry.size();
        let is_large = large && size >= large_limit;
        let newest = entry.mtime().max(entry.atime());
        let is_old = old && size >= options.old_min_size && newest < cutoff;
        if !(is_large || is_old) || in_trash(id) {
            continue;
        }
        if is_large {
            out.push(Item {
                id,
                category: Category::Large,
                reason: Reason::LargerThan { limit: large_limit },
            });
        }
        if is_old {
            out.push(Item {
                id,
                category: Category::Old,
                reason: Reason::NotUsedSince { newest, limit_days },
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classifier::{DEFAULT_OLD_MIN_SIZE, FolderKind};
    use crate::index::{EntryId, EntryMeta, IndexBuilder};
    use std::ffi::OsStr;

    const HOME: &str = "/Users/u";
    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = SECONDS_PER_DAY;
    const MB: u64 = 1_000_000;

    fn dir() -> EntryMeta {
        EntryMeta {
            kind: EntryKind::Dir,
            alloc_size: 0,
            mtime: NOW,
            atime: NOW,
        }
    }

    /// A file with its dates given in days before `NOW`.
    fn file(size: u64, mtime_days_ago: i64, atime_days_ago: i64) -> EntryMeta {
        EntryMeta {
            kind: EntryKind::File,
            alloc_size: size,
            mtime: NOW - mtime_days_ago * DAY,
            atime: NOW - atime_days_ago * DAY,
        }
    }

    fn options(categories: &[Category]) -> ClassifyOptions {
        ClassifyOptions {
            home: HOME.into(),
            large_limit: 500 * MB,
            age_limit_days: 365,
            old_min_size: DEFAULT_OLD_MIN_SIZE,
            now: NOW,
            categories: categories.iter().copied().collect(),
            ..ClassifyOptions::default()
        }
    }

    /// Adds the files to the root of an index at `HOME`.
    fn index(files: &[(&str, EntryMeta)]) -> (Index, Vec<EntryId>) {
        let mut b = IndexBuilder::new(HOME, dir());
        let root = b.root();
        let ids = files
            .iter()
            .map(|(name, meta)| b.push(root, OsStr::new(name), *meta).unwrap())
            .collect();
        (b.finish(), ids)
    }

    fn categories_of(items: &[Item], id: EntryId) -> Vec<Category> {
        items
            .iter()
            .filter(|i| i.id == id)
            .map(|i| i.category)
            .collect()
    }

    #[test]
    fn large_limit_is_inclusive() {
        let (index, ids) = index(&[
            ("at", file(500 * MB, 0, 0)),
            ("below", file(500 * MB - 1, 0, 0)),
            ("above", file(2_000 * MB, 0, 0)),
        ]);
        let items = file_rules(&index, &options(&[Category::Large]));
        assert_eq!(
            items.iter().map(|i| i.id).collect::<Vec<_>>(),
            [ids[0], ids[2]]
        );
        assert_eq!(items[0].reason, Reason::LargerThan { limit: 500 * MB });
    }

    #[test]
    fn old_needs_both_dates_past_the_limit() {
        let (index, ids) = index(&[
            ("both-old", file(MB, 400, 500)),
            ("opened-recently", file(MB, 800, 10)),
            ("changed-recently", file(MB, 10, 800)),
            ("new", file(MB, 0, 0)),
        ]);
        let items = file_rules(&index, &options(&[Category::Old]));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, ids[0]);
        assert_eq!(
            items[0].reason,
            Reason::NotUsedSince {
                newest: NOW - 400 * DAY,
                limit_days: 365
            }
        );
    }

    #[test]
    fn old_limit_edges() {
        let at = NOW - 365 * DAY;
        let meta = |t: i64| EntryMeta {
            mtime: t,
            atime: t,
            ..file(MB, 0, 0)
        };
        let (index, ids) = index(&[
            ("exactly", meta(at)),
            ("one-second-more", meta(at - 1)),
            (
                "small",
                EntryMeta {
                    alloc_size: DEFAULT_OLD_MIN_SIZE - 1,
                    ..meta(at - 1)
                },
            ),
        ]);
        let items = file_rules(&index, &options(&[Category::Old]));
        assert_eq!(items.iter().map(|i| i.id).collect::<Vec<_>>(), [ids[1]]);
    }

    #[test]
    fn one_file_can_be_large_and_old() {
        let (index, ids) = index(&[("big-old.mov", file(600 * MB, 1000, 1000))]);
        let items = file_rules(&index, &options(&[Category::Large, Category::Old]));
        assert_eq!(
            categories_of(&items, ids[0]),
            [Category::Large, Category::Old]
        );
        // Only the selected categories run.
        let items = file_rules(&index, &options(&[Category::Old]));
        assert_eq!(categories_of(&items, ids[0]), [Category::Old]);
        assert!(file_rules(&index, &options(&[Category::Cache])).is_empty());
    }

    #[test]
    fn folders_symlinks_and_trash_are_skipped() {
        let mut b = IndexBuilder::new(HOME, dir());
        let root = b.root();
        let big_dir = b.push(root, OsStr::new("big"), dir()).unwrap();
        b.push(big_dir, OsStr::new("a"), file(300 * MB, 0, 0))
            .unwrap();
        b.push(big_dir, OsStr::new("b"), file(300 * MB, 0, 0))
            .unwrap();
        b.push(
            root,
            OsStr::new("link"),
            EntryMeta {
                kind: EntryKind::Symlink,
                ..file(600 * MB, 1000, 1000)
            },
        )
        .unwrap();
        let trash = b.push(root, OsStr::new(".Trash"), dir()).unwrap();
        let sub = b.push(trash, OsStr::new("sub"), dir()).unwrap();
        b.push(sub, OsStr::new("old.iso"), file(600 * MB, 1000, 1000))
            .unwrap();
        let index = b.finish();

        let items = file_rules(&index, &options(&Category::ALL));
        assert!(items.is_empty(), "{items:?}");

        // The Trash folder itself is still an item of the Trash category.
        let trash_items = super::super::classify(&index, &options(&Category::ALL));
        assert!(
            trash_items
                .iter()
                .any(|i| i.id == trash && i.reason == Reason::TrashFolder)
        );
        assert!(!trash_items.iter().any(|i| matches!(
            i.reason,
            Reason::InFolder {
                kind: FolderKind::AppCache
            }
        )));
    }

    #[test]
    fn cutoff_does_not_overflow() {
        let (index, _) = index(&[("f", file(MB, 0, 0))]);
        let o = ClassifyOptions {
            now: i64::MIN + 1,
            age_limit_days: u32::MAX,
            ..options(&[Category::Old])
        };
        assert!(file_rules(&index, &o).is_empty());
    }
}
