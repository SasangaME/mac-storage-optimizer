//! Text output for `mso scan`, and helpers that `mso review` also uses.

use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use mso_core::index::{EntryId, Index};
use mso_core::scanner::{Progress, Scan, ScanIssue};
use mso_core::units::format_size;

/// What to show in the report.
#[derive(Debug, Clone)]
pub struct View {
    /// The number of rows in each table.
    pub top: usize,
    pub files: bool,
    pub dirs: bool,
    /// The most unreadable paths to list.
    pub issue_limit: usize,
}

/// Writes the scan summary, the tables, and the unreadable paths.
pub fn write(out: &mut impl Write, scan: &Scan, view: &View) -> io::Result<()> {
    header(out, scan)?;
    let index = &scan.index;

    if view.files {
        let ids = index.largest_files(view.top);
        table(out, index, "Largest files", &ids)?;
    }
    if view.dirs {
        let ids = index.largest_dirs(view.top);
        table(out, index, "Largest folders", &ids)?;
    }

    if !scan.skipped_volumes.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "Other volumes not scanned ({}). Use --cross-volumes to include them:",
            scan.skipped_volumes.len()
        )?;
        for p in &scan.skipped_volumes {
            writeln!(out, "  {}", p.display())?;
        }
    }

    issues(
        out,
        "Paths that could not be read",
        &scan.issues,
        view.issue_limit,
    )
}

/// Writes the scanned path, the total size, the number of entries, and the time.
pub fn header(out: &mut impl Write, scan: &Scan) -> io::Result<()> {
    let index = &scan.index;
    let root = index.path(index.root()).unwrap_or_default();
    writeln!(out, "Scanned   {}", root.display())?;
    writeln!(out, "Total     {}", format_size(index.total_size()))?;
    writeln!(
        out,
        "Entries   {}  ({})",
        format_count(index.entry_count() as u64),
        format_duration(scan.elapsed)
    )?;
    if scan.cancelled {
        writeln!(
            out,
            "Stopped   The scan was stopped. The results are not complete."
        )?;
    }
    Ok(())
}

/// Writes up to `limit` issues under `title`. Writes nothing if there are none.
pub fn issues(
    out: &mut impl Write,
    title: &str,
    issues: &[ScanIssue],
    limit: usize,
) -> io::Result<()> {
    if issues.is_empty() {
        return Ok(());
    }
    writeln!(out)?;
    writeln!(out, "{title} ({}):", issues.len())?;
    for issue in issues.iter().take(limit) {
        writeln!(out, "  {}  ({})", issue.path.display(), issue.error)?;
    }
    let hidden = issues.len().saturating_sub(limit);
    if hidden > 0 {
        writeln!(
            out,
            "  ... and {hidden} more. Use --all-issues to show all."
        )?;
    }
    Ok(())
}

fn table(out: &mut impl Write, index: &Index, title: &str, ids: &[EntryId]) -> io::Result<()> {
    writeln!(out)?;
    writeln!(out, "{title}")?;
    if ids.is_empty() {
        writeln!(out, "  (none)")?;
        return Ok(());
    }
    for id in ids {
        let (Some(entry), Some(path)) = (index.get(*id), index.path(*id)) else {
            continue;
        };
        writeln!(
            out,
            "  {:>10}  {}",
            format_size(entry.size()),
            path.display()
        )?;
    }
    Ok(())
}

/// One line of live progress, cut to `width` characters.
pub fn progress_line(p: &Progress, width: usize) -> String {
    let head = format!(
        "{} files, {} folders, {}  ",
        format_count(p.files),
        format_count(p.dirs),
        format_size(p.bytes)
    );
    let room = width.saturating_sub(head.chars().count() + 1);
    format!("{head}{}", shorten(&p.current, room))
}

/// The path, with its start replaced by `…` if it has more than `max` characters.
fn shorten(path: &Path, max: usize) -> String {
    let s = path.display().to_string();
    let n = s.chars().count();
    if n <= max {
        return s;
    }
    if max == 0 {
        return String::new();
    }
    let tail: String = s.chars().skip(n - (max - 1)).collect();
    format!("…{tail}")
}

/// A count with `,` between groups of three digits.
pub fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1} s")
    } else {
        let whole = d.as_secs();
        format!("{}m {:02}s", whole / 60, whole % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(1_234_567), "1,234,567");
    }

    #[test]
    fn durations() {
        assert_eq!(format_duration(Duration::from_millis(1234)), "1.2 s");
        assert_eq!(format_duration(Duration::from_secs(125)), "2m 05s");
    }

    #[test]
    fn shorten_keeps_the_end() {
        let p = Path::new("/Users/me/Library/Caches/com.example");
        assert_eq!(shorten(p, 100), p.display().to_string());
        let s = shorten(p, 12);
        assert_eq!(s.chars().count(), 12);
        assert!(s.starts_with('…') && s.ends_with("com.example"));
        assert_eq!(shorten(p, 0), "");
    }

    #[test]
    fn progress_line_fits_the_width() {
        let p = Progress {
            files: 12_345,
            dirs: 678,
            bytes: 9_876_543_210,
            current: "/a/very/long/path/that/goes/on/and/on/for/a/while".into(),
        };
        let line = progress_line(&p, 60);
        assert!(line.chars().count() < 60, "{line}");
        assert!(line.starts_with("12,345 files, 678 folders, 9.9 GB"));
    }
}
