//! Protected paths (FR-33): the paths that the cleaner never removes, even if the user selects
//! them.
//!
//! # Rules
//!
//! Each rule has a scope:
//!
//! - [`Scope::Tree`]: the path and everything below it are protected. For data that makes the
//!   system or an app stop working if it is removed, for example `~/Library/Keychains`.
//! - [`Scope::Exact`]: only the path itself is protected. The files below it can be removed.
//!   For folders that must stay, for example `~/Documents` or `~/Library/Caches`.
//!
//! A rule component `*` matches any one name, for example `/Users/*`.
//!
//! # The check
//!
//! [`ProtectedPaths::check`] refuses a path if one of these is true:
//!
//! 1. It is not absolute, or it has a `..` component.
//! 2. It is the path of a rule.
//! 3. It is below a [`Scope::Tree`] rule.
//! 4. It is above any rule. A request for `~/Library` contains `~/Library/Keychains`.
//! 5. It is a mount point: it is on a different volume from its parent folder.
//!
//! # How paths are compared
//!
//! - The check resolves the symbolic links in the parent folder, but not the last name. Thus
//!   `/tmp/x` is `/private/tmp/x`. A symbolic link to `/System` is not refused, because the
//!   cleaner removes the link, not its target. The cleaner must remove the path that
//!   [`check`](ProtectedPaths::check) returns.
//! - The comparison ignores case and the Unicode form (NFC or NFD), as APFS does by default.
//!   Thus `~/DOCUMENTS` is `~/Documents`.
//! - The rules are resolved in the same way. If the last name of a rule is a symbolic link,
//!   its target is protected too.
//! - `/System/Volumes/Data/...` (the firmlinked data volume) is below the `/System` tree rule.

use std::fmt;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

/// How much of the tree below a rule path is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Only the path itself.
    Exact,
    /// The path and everything below it.
    Tree,
}

/// System rules, as absolute paths.
const SYSTEM_RULES: &[(&str, Scope)] = &[
    ("/", Scope::Exact),
    ("/System", Scope::Tree),
    ("/Library", Scope::Tree),
    ("/bin", Scope::Tree),
    ("/sbin", Scope::Tree),
    ("/usr", Scope::Tree),
    ("/opt", Scope::Tree),
    ("/Applications", Scope::Exact),
    ("/Users", Scope::Exact),
    ("/Users/*", Scope::Exact),
    ("/Volumes", Scope::Exact),
    ("/Volumes/*", Scope::Exact),
    ("/cores", Scope::Exact),
    // `/etc`, `/tmp`, and `/var` are symbolic links into `/private`.
    ("/etc", Scope::Exact),
    ("/tmp", Scope::Exact),
    ("/var", Scope::Exact),
    ("/private", Scope::Exact),
    ("/private/etc", Scope::Tree),
    ("/private/tmp", Scope::Exact),
    ("/private/var", Scope::Exact),
    ("/private/var/db", Scope::Tree),
    ("/private/var/root", Scope::Tree),
    ("/private/var/vm", Scope::Tree),
    ("/private/var/folders", Scope::Exact),
    ("/private/var/tmp", Scope::Exact),
];

/// Rules relative to the home folder. `""` is the home folder itself.
const HOME_RULES: &[(&str, Scope)] = &[
    ("", Scope::Exact),
    (".Trash", Scope::Exact),
    (".ssh", Scope::Tree),
    (".gnupg", Scope::Tree),
    ("Applications", Scope::Exact),
    ("Desktop", Scope::Exact),
    ("Documents", Scope::Exact),
    ("Downloads", Scope::Exact),
    ("Movies", Scope::Exact),
    ("Music", Scope::Exact),
    ("Pictures", Scope::Exact),
    ("Pictures/Photos Library.photoslibrary", Scope::Tree),
    ("Public", Scope::Exact),
    ("Library", Scope::Exact),
    ("Library/Accounts", Scope::Tree),
    ("Library/Application Support", Scope::Exact),
    ("Library/Caches", Scope::Exact),
    ("Library/Calendars", Scope::Tree),
    ("Library/Containers", Scope::Exact),
    ("Library/Developer", Scope::Exact),
    ("Library/Group Containers", Scope::Exact),
    ("Library/Keychains", Scope::Tree),
    ("Library/Logs", Scope::Exact),
    ("Library/Mail", Scope::Tree),
    ("Library/Messages", Scope::Tree),
    ("Library/Mobile Documents", Scope::Tree),
];

/// Why [`ProtectedPaths::check`] refused a path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the path is not absolute")]
    NotAbsolute,
    #[error("the path has a `..` component")]
    ParentComponent,
    #[error("the path is protected ({rule})")]
    IsProtected { rule: String },
    #[error("the path is inside a protected folder ({rule})")]
    InsideProtected { rule: String },
    #[error("the path contains a protected path ({rule})")]
    ContainsProtected { rule: String },
    #[error("the path is a mount point")]
    MountPoint,
}

/// One part of a rule path, already folded (see [`fold`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Name(String),
    Any,
}

impl Part {
    fn matches(&self, name: &str) -> bool {
        match self {
            Part::Name(n) => n == name,
            Part::Any => true,
        }
    }
}

#[derive(Debug, Clone)]
struct Rule {
    /// The rule as written, for messages. `~` is replaced by the home folder.
    display: String,
    parts: Vec<Part>,
    scope: Scope,
}

/// The list of protected paths. The cleaner checks each path with it.
#[derive(Debug, Clone)]
pub struct ProtectedPaths {
    rules: Vec<Rule>,
}

impl ProtectedPaths {
    /// The built-in rules: the system rules, and the rules below `home`.
    /// Tests give a temporary folder as `home`.
    pub fn for_home(home: &Path) -> Self {
        let mut paths = Self { rules: Vec::new() };
        for &(path, scope) in SYSTEM_RULES {
            paths.push(Path::new(path), scope);
        }
        for &(rel, scope) in HOME_RULES {
            let path = if rel.is_empty() {
                home.to_path_buf()
            } else {
                home.join(rel)
            };
            paths.push(&path, scope);
        }
        paths
    }

    /// Adds a folder that the user protects (M4 settings). The folder and everything below it
    /// are protected. A path that is not absolute or has `..` is ignored and returns `false`.
    pub fn add(&mut self, path: &Path) -> bool {
        self.push(path, Scope::Tree)
    }

    /// The rules, as written (with `~` replaced), and their scopes.
    pub fn rules(&self) -> impl Iterator<Item = (&str, Scope)> {
        self.rules.iter().map(|r| (r.display.as_str(), r.scope))
    }

    fn push(&mut self, path: &Path, scope: Scope) -> bool {
        let Ok(resolved) = resolve(path) else {
            return false;
        };
        let display = path.display().to_string();
        let mut add = |p: &Path| {
            let parts = key(p)
                .into_iter()
                .map(|name| {
                    if name == "*" {
                        Part::Any
                    } else {
                        Part::Name(name)
                    }
                })
                .collect::<Vec<_>>();
            if !self
                .rules
                .iter()
                .any(|r| r.parts == parts && r.scope == scope)
            {
                self.rules.push(Rule {
                    display: display.clone(),
                    parts,
                    scope,
                });
            }
        };
        add(&resolved);
        // If the last name is a symbolic link, protect its target too.
        if let Ok(target) = fs::canonicalize(&resolved)
            && target != resolved
        {
            add(&target);
        }
        true
    }

    /// Checks `path`. On success, returns the path with the symbolic links of its parent
    /// folder resolved. The cleaner must remove this returned path, not `path`.
    pub fn check(&self, path: &Path) -> Result<PathBuf, Refusal> {
        let resolved = resolve(path)?;
        let names = key(&resolved);

        let matches_prefix =
            |parts: &[Part], names: &[String]| parts.iter().zip(names).all(|(p, n)| p.matches(n));

        // 2. The path of a rule.
        if let Some(r) = self
            .rules
            .iter()
            .find(|r| r.parts.len() == names.len() && matches_prefix(&r.parts, &names))
        {
            return Err(Refusal::IsProtected {
                rule: r.display.clone(),
            });
        }
        // 3. Below a tree rule.
        if let Some(r) = self.rules.iter().find(|r| {
            r.scope == Scope::Tree
                && r.parts.len() < names.len()
                && matches_prefix(&r.parts, &names)
        }) {
            return Err(Refusal::InsideProtected {
                rule: r.display.clone(),
            });
        }
        // 4. Above a rule.
        if let Some(r) = self
            .rules
            .iter()
            .find(|r| r.parts.len() > names.len() && matches_prefix(&r.parts, &names))
        {
            return Err(Refusal::ContainsProtected {
                rule: r.display.clone(),
            });
        }
        // 5. A mount point.
        if is_mount_point(&resolved) {
            return Err(Refusal::MountPoint);
        }
        Ok(resolved)
    }
}

/// Makes `path` absolute and clean, and resolves the symbolic links of its parent folder.
/// The last name is kept as it is.
fn resolve(path: &Path) -> Result<PathBuf, Refusal> {
    if !path.is_absolute() {
        return Err(Refusal::NotAbsolute);
    }
    let mut names = Vec::new();
    for c in path.components() {
        match c {
            Component::Normal(n) => names.push(n),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => return Err(Refusal::ParentComponent),
            Component::Prefix(_) => return Err(Refusal::NotAbsolute),
        }
    }
    let Some((last, parent_names)) = names.split_last() else {
        return Ok(PathBuf::from("/"));
    };
    let mut parent = PathBuf::from("/");
    parent.extend(parent_names);
    Ok(resolve_existing(&parent).join(last))
}

/// Resolves the symbolic links of the longest part of `path` that exists, and appends the
/// rest unchanged.
fn resolve_existing(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut head = path;
    loop {
        if let Ok(real) = fs::canonicalize(head) {
            let mut out = real;
            out.extend(rest.iter().rev());
            return out;
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                head = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The names of `path`, folded for comparison.
fn key(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(fold(&n.to_string_lossy())),
            _ => None,
        })
        .collect()
}

/// Folds a name as APFS compares names by default: case-insensitive, any Unicode form.
fn fold(name: &str) -> String {
    name.to_lowercase().nfd().collect()
}

/// True if `path` exists and is on a different volume from its parent folder.
fn is_mount_point(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    match (fs::symlink_metadata(path), fs::metadata(parent)) {
        (Ok(m), Ok(p)) => m.dev() != p.dev(),
        _ => false,
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Scope::Exact => "exact",
            Scope::Tree => "tree",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_ignores_case_and_unicode_form() {
        let nfc = "Jos\u{e9}";
        let nfd = "Jose\u{301}";
        assert_eq!(fold(nfc), fold(nfd));
        assert_eq!(fold("DOCUMENTS"), fold("Documents"));
    }

    #[test]
    fn resolve_rejects_relative_and_parent() {
        assert_eq!(resolve(Path::new("a/b")), Err(Refusal::NotAbsolute));
        assert_eq!(resolve(Path::new("/a/../b")), Err(Refusal::ParentComponent));
        assert_eq!(resolve(Path::new("/")).unwrap(), PathBuf::from("/"));
    }

    #[test]
    fn resolve_keeps_last_name_and_cleans() {
        // `/tmp` is a symbolic link to `/private/tmp`. As the last name it stays.
        assert_eq!(resolve(Path::new("/tmp")).unwrap(), PathBuf::from("/tmp"));
        assert_eq!(
            resolve(Path::new("/tmp/./x/")).unwrap(),
            PathBuf::from("/private/tmp/x")
        );
    }

    #[test]
    fn resolve_missing_parent_keeps_rest() {
        let p = resolve(Path::new("/tmp/mso-no-such-dir/a/b")).unwrap();
        assert_eq!(p, PathBuf::from("/private/tmp/mso-no-such-dir/a/b"));
    }

    #[test]
    fn wildcard_rule_matches_one_name() {
        let paths = ProtectedPaths::for_home(Path::new("/Users/nobody-mso-test"));
        assert!(matches!(
            paths.check(Path::new("/Users/someone-else")),
            Err(Refusal::IsProtected { .. })
        ));
        assert!(matches!(
            paths.check(Path::new("/Users")),
            Err(Refusal::IsProtected { .. })
        ));
    }
}
