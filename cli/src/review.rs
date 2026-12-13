//! Text output for `mso review`.
//!
//! The report has a summary table with one row for each category, then a table for each
//! category that has items. Each item has its size, its date of last change, its path, and
//! the reason, on the next line.

use std::io::{self, Write};

use mso_core::classifier::{Category, CategorySet, Item};
use mso_core::duplicates::{DuplicateProgress, Duplicates, Stage};
use mso_core::index::Index;
use mso_core::scanner::Scan;
use mso_core::units::{format_date, format_size};

use crate::report::{self, format_count, format_duration};

/// The width of the first column of the summary table.
const TITLE_WIDTH: usize = 26;

/// What to show in the report.
#[derive(Debug, Clone)]
pub struct View {
    /// The most items to show in each category.
    pub top: usize,
    /// The categories whose rules ran.
    pub categories: CategorySet,
    /// The duplicate finder ran.
    pub duplicates_searched: bool,
    /// The most unreadable paths to list.
    pub issue_limit: usize,
}

/// Writes the review of `items`, the result of the classifier for `scan`.
pub fn write(
    out: &mut impl Write,
    scan: &Scan,
    items: &[Item],
    duplicates: Option<&Duplicates>,
    view: &View,
) -> io::Result<()> {
    let index = &scan.index;
    report::header(out, scan)?;
    if let Some(d) = duplicates {
        writeln!(
            out,
            "Compared  {}  ({})",
            counted(
                d.groups.len(),
                "group of duplicates",
                "groups of duplicates"
            ),
            format_duration(d.elapsed)
        )?;
        if d.cancelled {
            writeln!(
                out,
                "Stopped   The search for duplicates was stopped. No duplicates are shown."
            )?;
        }
    }

    // Summary.
    writeln!(out)?;
    writeln!(
        out,
        "{:<TITLE_WIDTH$}{:>8}  {:>10}",
        "Category", "Items", "Size"
    )?;
    for category in view.categories.iter() {
        let title = category.title();
        if category == Category::Duplicate && !view.duplicates_searched {
            writeln!(
                out,
                "{title:<TITLE_WIDTH$}{:>8}  {:>10}  Not searched. Use --duplicates.",
                "-", "-"
            )?;
            continue;
        }
        let (count, size) = category_total(index, items, category);
        writeln!(
            out,
            "{title:<TITLE_WIDTH$}{:>8}  {:>10}",
            format_count(count as u64),
            format_size(size)
        )?;
    }
    let all = index.size_of_all(items.iter().map(|i| i.id));
    writeln!(
        out,
        "{:<TITLE_WIDTH$}{:>8}  {:>10}  Each file counted one time.",
        "All categories",
        format_count(items.len() as u64),
        format_size(all)
    )?;

    // One table for each category with items.
    for category in view.categories.iter() {
        category_table(out, index, items, category, view.top)?;
    }

    report::issues(
        out,
        "Paths that could not be read",
        &scan.issues,
        view.issue_limit,
    )?;
    if let Some(d) = duplicates {
        report::issues(
            out,
            "Files that could not be compared",
            &d.issues,
            view.issue_limit,
        )?;
    }
    Ok(())
}

/// The number of items of `category` and their total size. The items of one category do not
/// contain each other, so the sizes add up.
fn category_total(index: &Index, items: &[Item], category: Category) -> (usize, u64) {
    items
        .iter()
        .filter(|i| i.category == category)
        .fold((0, 0u64), |(n, size), i| {
            let s = index.get(i.id).map_or(0, |e| e.size());
            (n + 1, size.saturating_add(s))
        })
}

fn category_table(
    out: &mut impl Write,
    index: &Index,
    items: &[Item],
    category: Category,
    top: usize,
) -> io::Result<()> {
    let mut rows: Vec<&Item> = items.iter().filter(|i| i.category == category).collect();
    if rows.is_empty() {
        return Ok(());
    }
    let size = |i: &Item| index.get(i.id).map_or(0, |e| e.size());
    rows.sort_by(|a, b| size(b).cmp(&size(a)).then(a.id.cmp(&b.id)));
    let (count, total) = category_total(index, items, category);

    writeln!(out)?;
    writeln!(
        out,
        "{} ({}, {})",
        category.title(),
        counted(count, "item", "items"),
        format_size(total)
    )?;
    for item in rows.iter().take(top) {
        let (Some(entry), Some(path)) = (index.get(item.id), index.path(item.id)) else {
            continue;
        };
        writeln!(
            out,
            "  {:>10}  {}  {}",
            format_size(entry.size()),
            format_date(entry.mtime()),
            path.display()
        )?;
        writeln!(out, "  {:>10}  {:10}  {}", "", "", item.reason)?;
    }
    let hidden = rows.len().saturating_sub(top);
    if hidden > 0 {
        writeln!(
            out,
            "  ... and {} more. Use -n to show more.",
            format_count(hidden as u64)
        )?;
    }
    Ok(())
}

/// `n` and the noun, for example "1 item" or "1,200 items".
fn counted(n: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        format_count(n as u64),
        if n == 1 { one } else { many }
    )
}

/// One line of live progress for the duplicate finder.
pub fn duplicate_progress_line(p: &DuplicateProgress) -> String {
    let step = match p.stage {
        Stage::Length => "Duplicates 1/3: reading file details",
        Stage::Partial => "Duplicates 2/3: comparing the start and end of files",
        Stage::Full => "Duplicates 3/3: comparing all contents",
    };
    let mut line = format!(
        "{step}  {} of {} files",
        format_count(p.files_done),
        format_count(p.files_total)
    );
    if p.bytes_total > 0 {
        line.push_str(&format!(
            ", {} of {}",
            format_size(p.bytes_done),
            format_size(p.bytes_total)
        ));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_progress() {
        let p = DuplicateProgress {
            stage: Stage::Full,
            files_done: 1_200,
            files_total: 3_400,
            bytes_done: 1_500_000_000,
            bytes_total: 4_000_000_000,
        };
        assert_eq!(
            duplicate_progress_line(&p),
            "Duplicates 3/3: comparing all contents  1,200 of 3,400 files, 1.5 GB of 4.0 GB"
        );
        let p = DuplicateProgress {
            stage: Stage::Length,
            bytes_total: 0,
            ..p
        };
        assert!(duplicate_progress_line(&p).ends_with("1,200 of 3,400 files"));
    }
}
