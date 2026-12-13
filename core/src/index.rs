//! In-memory scan results.
//!
//! The layout keeps a scan of 1 million files well under 500 MB:
//!
//! - All entries live in one arena (`Vec<Entry>`). An [`EntryId`] is a `u32` index into it.
//! - An entry keeps only its own name, never its full path. [`Index::path`] rebuilds the path
//!   by walking up the parents.
//! - The tree is stored inside the entries (`first_child` / `next_sibling`), so a directory
//!   needs no `Vec` of its own.
//! - An entry is 56 bytes, plus its name on the heap.
//!
//! The scanner fills an [`IndexBuilder`]. [`IndexBuilder::finish`] adds up the folder totals
//! and returns an [`Index`], which is read-only.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// Marks "no entry" in the `u32` link fields.
const NONE: u32 = u32::MAX;

/// Refers to one entry in an [`Index`] or [`IndexBuilder`].
///
/// An ID is only valid for the index that made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryId(u32);

impl EntryId {
    fn idx(self) -> usize {
        self.0 as usize
    }

    fn from_raw(raw: u32) -> Option<Self> {
        (raw != NONE).then_some(Self(raw))
    }
}

/// The type of a filesystem entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EntryKind {
    File,
    Dir,
    /// The scanner does not follow symbolic links. The size is that of the link itself.
    Symlink,
    /// Sockets, FIFOs, device files.
    Other,
}

/// The metadata the scanner gives for one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryMeta {
    pub kind: EntryKind,
    /// Bytes allocated on disk (`st_blocks * 512`), not the logical length.
    pub alloc_size: u64,
    /// Date of last change, in Unix seconds.
    pub mtime: i64,
    /// Date of last access, in Unix seconds.
    pub atime: i64,
}

/// One file, directory, or other entry in the index.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The file name. For the root entry, the full path of the scan root.
    name: Box<OsStr>,
    /// Allocated bytes. In a finished [`Index`], a directory's size includes all its descendants.
    size: u64,
    mtime: i64,
    atime: i64,
    parent: u32,
    first_child: u32,
    next_sibling: u32,
    kind: EntryKind,
}

impl Entry {
    /// The file name. For the root entry, the full path of the scan root.
    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }

    /// Bytes on disk. For a directory in a finished [`Index`]: the directory itself plus
    /// everything below it.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Date of last change, in Unix seconds.
    pub fn mtime(&self) -> i64 {
        self.mtime
    }

    /// Date of last access, in Unix seconds.
    pub fn atime(&self) -> i64 {
        self.atime
    }

    /// The parent directory. `None` for the root entry.
    pub fn parent(&self) -> Option<EntryId> {
        EntryId::from_raw(self.parent)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IndexError {
    #[error("entry {0:?} does not exist in this index")]
    UnknownParent(EntryId),
    #[error("entry {0:?} is not a directory")]
    ParentNotDir(EntryId),
    #[error("invalid file name {0:?}")]
    InvalidName(Box<OsStr>),
    #[error("the index is full ({} entries)", NONE)]
    Full,
}

/// Collects entries during a scan. Call [`finish`](Self::finish) to get the [`Index`].
///
/// A parent is always added before its children. Thus each parent ID is smaller than the IDs
/// of its children, and `finish` can add up the folder totals in one backward pass.
#[derive(Debug)]
pub struct IndexBuilder {
    entries: Vec<Entry>,
}

impl IndexBuilder {
    /// Starts an index whose root entry is `root`, the path the user scans.
    pub fn new(root: impl Into<PathBuf>, meta: EntryMeta) -> Self {
        let root: PathBuf = root.into();
        let root = Entry {
            name: root.into_os_string().into_boxed_os_str(),
            size: meta.alloc_size,
            mtime: meta.mtime,
            atime: meta.atime,
            parent: NONE,
            first_child: NONE,
            next_sibling: NONE,
            kind: meta.kind,
        };
        Self {
            entries: vec![root],
        }
    }

    pub fn root(&self) -> EntryId {
        EntryId(0)
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Adds `name` as a child of the directory `parent`.
    ///
    /// `name` must be one path component: not empty, not `.` or `..`, and without `/`.
    pub fn push(
        &mut self,
        parent: EntryId,
        name: &OsStr,
        meta: EntryMeta,
    ) -> Result<EntryId, IndexError> {
        let bytes = name.as_bytes();
        if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
            return Err(IndexError::InvalidName(name.into()));
        }

        let parent_entry = self
            .entries
            .get(parent.idx())
            .ok_or(IndexError::UnknownParent(parent))?;
        if !parent_entry.is_dir() {
            return Err(IndexError::ParentNotDir(parent));
        }
        let next_sibling = parent_entry.first_child;

        let raw = u32::try_from(self.entries.len())
            .ok()
            .filter(|&raw| raw != NONE)
            .ok_or(IndexError::Full)?;

        self.entries.push(Entry {
            name: name.into(),
            size: meta.alloc_size,
            mtime: meta.mtime,
            atime: meta.atime,
            parent: parent.0,
            first_child: NONE,
            next_sibling,
            kind: meta.kind,
        });
        self.entries[parent.idx()].first_child = raw;
        Ok(EntryId(raw))
    }

    /// Adds up the folder totals and returns the read-only index.
    pub fn finish(mut self) -> Index {
        // Children always come after their parent, so a backward pass sees each
        // directory only after all its descendants have been added to it.
        for i in (1..self.entries.len()).rev() {
            let size = self.entries[i].size;
            let parent = self.entries[i].parent as usize;
            self.entries[parent].size = self.entries[parent].size.saturating_add(size);
        }
        self.entries.shrink_to_fit();
        Index {
            entries: self.entries,
        }
    }
}

/// The read-only result of a scan.
#[derive(Debug)]
pub struct Index {
    entries: Vec<Entry>,
}

impl Index {
    /// The scan root. An index always has one.
    pub fn root(&self) -> EntryId {
        EntryId(0)
    }

    /// The number of entries, root included.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// The total size of the scan: the size of the root entry.
    pub fn total_size(&self) -> u64 {
        self.entries[0].size
    }

    pub fn get(&self, id: EntryId) -> Option<&Entry> {
        self.entries.get(id.idx())
    }

    /// The direct children of `id`, in no fixed order. Empty for files and unknown IDs.
    pub fn children(&self, id: EntryId) -> Children<'_> {
        Children {
            index: self,
            next: self.get(id).map_or(NONE, |e| e.first_child),
        }
    }

    /// Rebuilds the full path of `id` from its parents.
    pub fn path(&self, id: EntryId) -> Option<PathBuf> {
        let mut names = Vec::new();
        let mut entry = self.get(id)?;
        loop {
            names.push(entry.name());
            match entry.parent() {
                Some(parent) => entry = &self.entries[parent.idx()],
                None => break,
            }
        }
        let mut path = PathBuf::with_capacity(names.iter().map(|n| n.len() + 1).sum());
        for name in names.iter().rev() {
            path.push(name);
        }
        Some(path)
    }

    /// The entry at `path`, if `path` is the scan root or a path below it.
    ///
    /// The comparison is by path components and by exact bytes: no case folding and no
    /// Unicode normalization. The scan root is a canonical path, so give a canonical `path`
    /// too (no symbolic links, no `..`). A `..` component never matches.
    ///
    /// Each step reads the children of one directory, so the cost is the number of children
    /// along the path. Use it to find a few anchor folders, not once for each entry.
    pub fn find(&self, path: &Path) -> Option<EntryId> {
        let root = self.root();
        let rest = path.strip_prefix(self.entries[root.idx()].name()).ok()?;
        rest.components()
            .try_fold(root, |dir, component| match component {
                Component::Normal(name) => self
                    .children(dir)
                    .find(|&child| self.entries[child.idx()].name() == name),
                Component::CurDir => Some(dir),
                _ => None,
            })
    }

    /// All entries, root first. Parents come before their children.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (EntryId, &Entry)> {
        self.entries
            .iter()
            .enumerate()
            .map(|(i, e)| (EntryId(i as u32), e))
    }

    /// The space that `ids` use together. An ID that is given twice, or that is below a
    /// folder that `ids` also contains, is counted one time only. Unknown IDs count 0.
    ///
    /// Use it for a total across categories: a cache folder and a large file inside it are
    /// two items, but the same space.
    pub fn size_of_all(&self, ids: impl IntoIterator<Item = EntryId>) -> u64 {
        use std::collections::HashSet;
        let set: HashSet<EntryId> = ids.into_iter().collect();
        set.iter()
            .filter(|&&id| {
                let mut parent = self.get(id).and_then(|e| e.parent());
                while let Some(p) = parent {
                    if set.contains(&p) {
                        return false;
                    }
                    parent = self.entries[p.idx()].parent();
                }
                true
            })
            .filter_map(|&id| self.get(id))
            .map(|e| e.size)
            .fold(0u64, u64::saturating_add)
    }

    /// The `n` largest regular files, largest first.
    ///
    /// Symlinks and other special entries are not files here. Equal sizes are ordered by ID,
    /// so the result is the same each time.
    pub fn largest_files(&self, n: usize) -> Vec<EntryId> {
        self.largest(n, |_, e| e.kind == EntryKind::File)
    }

    /// The `n` largest directories by total size, largest first.
    ///
    /// The scan root is left out: it is always the largest, and [`total_size`](Self::total_size)
    /// gives its size. A directory and its subdirectories can all be in the result. Equal sizes
    /// are ordered by ID.
    pub fn largest_dirs(&self, n: usize) -> Vec<EntryId> {
        self.largest(n, |id, e| e.is_dir() && id != self.root())
    }

    /// Top-`n` selection with a min-heap of size `n`: O(entries · log n) time, O(n) memory.
    fn largest(&self, n: usize, keep: impl Fn(EntryId, &Entry) -> bool) -> Vec<EntryId> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        if n == 0 {
            return Vec::new();
        }
        // A larger key ranks higher: larger size first, then smaller ID.
        // `Reverse` around the key turns the max-heap into a min-heap, so the top is the
        // weakest entry kept so far.
        let mut heap: BinaryHeap<Reverse<(u64, Reverse<EntryId>)>> =
            BinaryHeap::with_capacity(n.min(self.entries.len()) + 1);
        for (id, e) in self.iter().filter(|&(id, e)| keep(id, e)) {
            let key = (e.size, Reverse(id));
            if heap.len() < n {
                heap.push(Reverse(key));
            } else if let Some(mut weakest) = heap.peek_mut()
                && key > weakest.0
            {
                *weakest = Reverse(key);
            }
        }
        // Ascending order of `Reverse(key)` is descending order of `key`.
        heap.into_sorted_vec()
            .into_iter()
            .map(|Reverse((_, Reverse(id)))| id)
            .collect()
    }
}

/// Iterator over the direct children of a directory. See [`Index::children`].
#[derive(Debug, Clone)]
pub struct Children<'a> {
    index: &'a Index,
    next: u32,
}

impl Iterator for Children<'_> {
    type Item = EntryId;

    fn next(&mut self) -> Option<EntryId> {
        let id = EntryId::from_raw(self.next)?;
        self.next = self.index.entries[id.idx()].next_sibling;
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    fn dir() -> EntryMeta {
        EntryMeta {
            kind: EntryKind::Dir,
            alloc_size: 0,
            mtime: 0,
            atime: 0,
        }
    }

    fn file(alloc_size: u64) -> EntryMeta {
        EntryMeta {
            kind: EntryKind::File,
            alloc_size,
            mtime: 100,
            atime: 200,
        }
    }

    fn name(s: &str) -> &OsStr {
        OsStr::new(s)
    }

    /// /scan
    /// ├── a/            (dir, own size 4096)
    /// │   ├── x  (10)
    /// │   └── b/
    /// │       └── y  (20)
    /// └── z  (5)
    fn sample() -> (Index, [EntryId; 5]) {
        let mut b = IndexBuilder::new("/scan", dir());
        let root = b.root();
        let a = b
            .push(
                root,
                name("a"),
                EntryMeta {
                    alloc_size: 4096,
                    ..dir()
                },
            )
            .unwrap();
        let x = b.push(a, name("x"), file(10)).unwrap();
        let bdir = b.push(a, name("b"), dir()).unwrap();
        let y = b.push(bdir, name("y"), file(20)).unwrap();
        let z = b.push(root, name("z"), file(5)).unwrap();
        (b.finish(), [a, x, bdir, y, z])
    }

    #[test]
    fn entry_stays_small() {
        // Memory budget: see the module docs. Raise this only with a new memory estimate.
        assert!(
            std::mem::size_of::<Entry>() <= 56,
            "{}",
            std::mem::size_of::<Entry>()
        );
    }

    #[test]
    fn folder_totals_include_descendants() {
        let (index, [a, x, bdir, y, z]) = sample();
        assert_eq!(index.get(y).unwrap().size(), 20);
        assert_eq!(index.get(bdir).unwrap().size(), 20);
        assert_eq!(index.get(x).unwrap().size(), 10);
        assert_eq!(index.get(a).unwrap().size(), 4096 + 10 + 20);
        assert_eq!(index.get(z).unwrap().size(), 5);
        assert_eq!(index.total_size(), 4096 + 10 + 20 + 5);
    }

    #[test]
    fn path_is_rebuilt_from_parents() {
        let (index, [_, _, _, y, z]) = sample();
        assert_eq!(index.path(index.root()).unwrap(), Path::new("/scan"));
        assert_eq!(index.path(y).unwrap(), Path::new("/scan/a/b/y"));
        assert_eq!(index.path(z).unwrap(), Path::new("/scan/z"));
    }

    #[test]
    fn children_lists_direct_children_only() {
        let (index, [a, x, bdir, y, z]) = sample();
        let mut root_children: Vec<_> = index.children(index.root()).collect();
        root_children.sort();
        assert_eq!(root_children, [a, z]);

        let mut a_children: Vec<_> = index.children(a).collect();
        a_children.sort();
        assert_eq!(a_children, [x, bdir]);

        assert_eq!(index.children(y).count(), 0);
        assert_eq!(index.get(y).unwrap().parent(), Some(bdir));
        assert_eq!(index.get(index.root()).unwrap().parent(), None);
    }

    #[test]
    fn metadata_is_kept() {
        let (index, [_, x, ..]) = sample();
        let e = index.get(x).unwrap();
        assert_eq!(e.name(), "x");
        assert_eq!(e.kind(), EntryKind::File);
        assert_eq!((e.mtime(), e.atime()), (100, 200));
    }

    #[test]
    fn iter_visits_parents_first() {
        let (index, _) = sample();
        assert_eq!(index.iter().len(), index.entry_count());
        for (id, e) in index.iter() {
            if let Some(parent) = e.parent() {
                assert!(parent < id);
            }
        }
    }

    #[test]
    fn non_utf8_names_round_trip() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(vec![b'f', 0xFF, b'o']);
        let mut b = IndexBuilder::new("/scan", dir());
        let id = b.push(b.root(), &raw, file(1)).unwrap();
        let index = b.finish();
        assert_eq!(index.get(id).unwrap().name(), raw.as_os_str());
        assert_eq!(index.path(id).unwrap(), Path::new("/scan").join(&raw));
    }

    #[test]
    fn push_rejects_bad_input() {
        let mut b = IndexBuilder::new("/scan", dir());
        let root = b.root();
        let f = b.push(root, name("f"), file(1)).unwrap();

        assert_eq!(
            b.push(f, name("g"), file(1)),
            Err(IndexError::ParentNotDir(f))
        );
        assert_eq!(
            b.push(EntryId(99), name("g"), file(1)),
            Err(IndexError::UnknownParent(EntryId(99)))
        );
        for bad in ["", ".", "..", "a/b"] {
            assert!(
                matches!(
                    b.push(root, name(bad), file(1)),
                    Err(IndexError::InvalidName(_))
                ),
                "{bad:?} was accepted"
            );
        }
        assert_eq!(b.entry_count(), 2);
    }

    #[test]
    fn unknown_ids_return_none() {
        let (index, _) = sample();
        assert!(index.get(EntryId(99)).is_none());
        assert!(index.path(EntryId(99)).is_none());
        assert_eq!(index.children(EntryId(99)).count(), 0);
    }

    #[test]
    fn largest_files_are_sorted_and_limited() {
        let (index, [_, x, _, y, z]) = sample();
        assert_eq!(index.largest_files(10), [y, x, z]);
        assert_eq!(index.largest_files(2), [y, x]);
        assert_eq!(index.largest_files(0), []);
    }

    #[test]
    fn largest_dirs_use_totals_and_skip_root() {
        let (index, [a, _, bdir, ..]) = sample();
        assert_eq!(index.largest_dirs(10), [a, bdir]);
        assert_eq!(index.largest_dirs(1), [a]);
    }

    #[test]
    fn largest_files_skip_symlinks_and_other() {
        let mut b = IndexBuilder::new("/scan", dir());
        let root = b.root();
        let f = b.push(root, name("f"), file(1)).unwrap();
        for (n, kind) in [("l", EntryKind::Symlink), ("s", EntryKind::Other)] {
            b.push(root, name(n), EntryMeta { kind, ..file(100) })
                .unwrap();
        }
        assert_eq!(b.finish().largest_files(10), [f]);
    }

    #[test]
    fn largest_breaks_ties_by_id() {
        let mut b = IndexBuilder::new("/scan", dir());
        let root = b.root();
        let ids: Vec<_> = (0..6)
            .map(|i| b.push(root, name(&format!("f{i}")), file(7)).unwrap())
            .collect();
        let index = b.finish();
        assert_eq!(index.largest_files(3), ids[..3]);
        assert_eq!(index.largest_files(10), ids);
    }

    #[test]
    fn largest_matches_full_sort() {
        // Pseudo-random sizes with many duplicates, against a plain sort as the reference.
        let mut b = IndexBuilder::new("/scan", dir());
        let root = b.root();
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        for i in 0..500 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            b.push(root, name(&format!("f{i}")), file(seed % 50))
                .unwrap();
        }
        let index = b.finish();
        let mut all: Vec<_> = index
            .iter()
            .filter(|(_, e)| e.kind() == EntryKind::File)
            .map(|(id, e)| (std::cmp::Reverse(e.size()), id))
            .collect();
        all.sort();
        for n in [1, 7, 50, 499, 500, 1000] {
            let want: Vec<_> = all.iter().take(n).map(|&(_, id)| id).collect();
            assert_eq!(index.largest_files(n), want, "n = {n}");
        }
    }

    #[test]
    fn find_walks_children_by_name() {
        let (index, [a, x, bdir, y, z]) = sample();
        let find = |p: &str| index.find(Path::new(p));
        assert_eq!(find("/scan"), Some(index.root()));
        assert_eq!(find("/scan/"), Some(index.root()));
        assert_eq!(find("/scan/a"), Some(a));
        assert_eq!(find("/scan/a/x"), Some(x));
        assert_eq!(find("/scan/a/b"), Some(bdir));
        assert_eq!(find("/scan/a/b/y"), Some(y));
        assert_eq!(find("/scan/z"), Some(z));
        assert_eq!(find("/scan//a/./b/"), Some(bdir));
    }

    #[test]
    fn find_returns_none_outside_the_index() {
        let (index, _) = sample();
        for p in [
            "/scan/missing",
            "/scan/a/missing",
            "/scan/z/below-a-file",
            "/scan/A",        // no case folding
            "/scan/a/b/../x", // `..` never matches
            "/scanner",       // root is compared by components, not by bytes
            "/",
            "/other/a",
            "scan/a",
            "",
        ] {
            assert_eq!(index.find(Path::new(p)), None, "{p:?}");
        }
    }

    #[test]
    fn find_matches_non_utf8_names() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(vec![b'f', 0xFF, b'o']);
        let mut b = IndexBuilder::new("/scan", dir());
        let id = b.push(b.root(), &raw, file(1)).unwrap();
        let index = b.finish();
        assert_eq!(index.find(&Path::new("/scan").join(&raw)), Some(id));
    }

    #[test]
    fn size_of_all_counts_nested_and_repeated_ids_once() {
        let (index, [a, x, bdir, y, z]) = sample();
        assert_eq!(index.size_of_all([]), 0);
        assert_eq!(index.size_of_all([x, z]), 15);
        assert_eq!(index.size_of_all([x, x, z]), 15);
        // `x`, `b`, and `y` are below `a`.
        assert_eq!(index.size_of_all([y, a, x, bdir]), 4096 + 30);
        assert_eq!(index.size_of_all([y, bdir]), 20);
        assert_eq!(index.size_of_all([index.root(), z]), index.total_size());
        assert_eq!(index.size_of_all([EntryId(99), z]), 5);
    }

    #[test]
    fn single_file_root() {
        let index = IndexBuilder::new("/scan/file.bin", file(42)).finish();
        assert_eq!(index.total_size(), 42);
        assert_eq!(index.entry_count(), 1);
    }
}
