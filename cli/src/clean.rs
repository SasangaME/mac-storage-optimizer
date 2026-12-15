//! Text output and questions for `mso remove`, `mso clean`, and `mso empty-trash`.
//!
//! The plan (the Dry Run result) goes to stdout. The questions go to stderr, and the answers
//! come from stdin. Without an answer (end of input), nothing is removed.

use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use mso_core::cleaner::{CleanReport, Method, PermanentConfirmation, Plan};
use mso_core::units::format_size;

use crate::report::{self, format_count};

/// Set while the CLI waits for an answer. Nothing changes on the disk then, so Ctrl-C exits
/// at once.
pub static ASKING: AtomicBool = AtomicBool::new(false);

/// What to show.
#[derive(Debug, Clone, Copy)]
pub struct View {
    /// The most items to show in each list.
    pub top: usize,
    /// The most unreadable paths to show.
    pub issue_limit: usize,
}

/// Writes the plan: the items, the paths that are not included, the unreadable paths, and
/// the totals that the user confirms (FR-32).
pub fn write_plan(out: &mut impl Write, plan: &Plan, view: &View) -> io::Result<()> {
    let title = if plan.empty_trash {
        "Remove permanently from the Trash"
    } else {
        match plan.method {
            Method::Trash => "Move to the Trash",
            Method::Permanent => "Remove permanently",
        }
    };
    writeln!(
        out,
        "{title} ({}):",
        counted(plan.items.len(), "item", "items")
    )?;
    if plan.items.is_empty() {
        writeln!(out, "  (none)")?;
    }
    for item in plan.items.iter().take(view.top) {
        writeln!(
            out,
            "  {:>10}  {}",
            format_size(item.bytes),
            item.path.display()
        )?;
    }
    more(out, plan.items.len(), view.top, "Use -n to show more.")?;

    if !plan.refused.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "Not included ({}):",
            format_count(plan.refused.len() as u64)
        )?;
        for (path, why) in &plan.refused {
            writeln!(out, "  {}  ({why})", path.display())?;
        }
    }
    report::issues(
        out,
        "Paths that could not be read",
        &plan.issues,
        view.issue_limit,
    )?;

    writeln!(out)?;
    writeln!(
        out,
        "Total     {}, {}",
        files(plan.files),
        format_size(plan.bytes)
    )?;
    if plan.cancelled {
        writeln!(
            out,
            "Stopped   The plan was stopped. It is not complete, and nothing was changed."
        )?;
    }
    Ok(())
}

/// The user's answer to the confirmation.
pub enum Answer {
    No,
    /// Yes. For a permanent removal, also the second confirmation.
    Yes(Option<PermanentConfirmation>),
}

/// Asks the user to confirm the plan, with the number of files and the size (FR-32). A
/// permanent removal needs a second confirmation: the user types `delete` (FR-31).
pub fn confirm(plan: &Plan) -> io::Result<Answer> {
    let what = format!("{} ({})", files(plan.files), format_size(plan.bytes));
    let question = if plan.empty_trash {
        format!("Empty the Trash: remove {what} permanently? [y/N] ")
    } else {
        match plan.method {
            Method::Trash => format!("Move {what} to the Trash? [y/N] "),
            Method::Permanent => format!("Remove {what} permanently? [y/N] "),
        }
    };
    let Some(answer) = ask(&question)? else {
        return Ok(Answer::No);
    };
    if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        return Ok(Answer::No);
    }
    if plan.method == Method::Trash {
        return Ok(Answer::Yes(None));
    }
    let Some(answer) =
        ask("This cannot be undone. Type \"delete\" to remove the files permanently: ")?
    else {
        return Ok(Answer::No);
    };
    if answer.trim() == "delete" {
        Ok(Answer::Yes(Some(plan.confirm_permanent())))
    } else {
        Ok(Answer::No)
    }
}

/// Writes `question` to stderr and reads one line from stdin. `None` at the end of the input.
fn ask(question: &str) -> io::Result<Option<String>> {
    let mut err = io::stderr().lock();
    write!(err, "{question}")?;
    err.flush()?;
    drop(err);

    ASKING.store(true, Ordering::SeqCst);
    let mut line = String::new();
    let read = io::stdin().lock().read_line(&mut line);
    ASKING.store(false, Ordering::SeqCst);
    if read? == 0 {
        // No new line was typed, so the next output starts on a new line.
        eprintln!();
        return Ok(None);
    }
    Ok(Some(line))
}

/// Writes the result of the removal (FR-36): the removed items, each item that was not
/// removed with the reason, and the space.
pub fn write_report(
    out: &mut impl Write,
    plan: &Plan,
    result: &CleanReport,
    log: &std::path::Path,
    view: &View,
) -> io::Result<()> {
    let title = match plan.method {
        Method::Trash => "Moved to the Trash",
        Method::Permanent => "Removed permanently",
    };
    writeln!(out)?;
    writeln!(
        out,
        "{title} ({}):",
        counted(result.removed.len(), "item", "items")
    )?;
    if result.removed.is_empty() {
        writeln!(out, "  (none)")?;
    }
    for item in result.removed.iter().take(view.top) {
        writeln!(
            out,
            "  {:>10}  {}",
            format_size(item.bytes),
            item.path.display()
        )?;
        if let Some(to) = &item.trash_path {
            writeln!(out, "  {:>10}  now {}", "", to.display())?;
        }
    }
    more(
        out,
        result.removed.len(),
        view.top,
        "The removal log has all items.",
    )?;

    if !result.failed.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "Not removed ({}):",
            format_count(result.failed.len() as u64)
        )?;
        for (path, why) in &result.failed {
            writeln!(out, "  {}  ({why})", path.display())?;
        }
    }

    writeln!(out)?;
    if result.bytes_in_trash > 0 {
        writeln!(
            out,
            "Space     {} is in the Trash. Empty the Trash to get the space back.",
            format_size(result.bytes_in_trash)
        )?;
    }
    if plan.method == Method::Permanent || result.bytes_freed > 0 {
        writeln!(
            out,
            "Space     {} is free again (an estimate).",
            format_size(result.bytes_freed)
        )?;
    }
    if result.cancelled {
        writeln!(
            out,
            "Stopped   The removal was stopped. The items above that were removed stay removed."
        )?;
    }
    if let Some(e) = &result.log_error {
        writeln!(
            out,
            "Log       Cannot write the removal log, so the removal stopped: {e}"
        )?;
    }
    writeln!(out, "Log       {}", log.display())?;
    Ok(())
}

/// "... and N more." if `total` is more than `shown`.
fn more(out: &mut impl Write, total: usize, shown: usize, hint: &str) -> io::Result<()> {
    let hidden = total.saturating_sub(shown);
    if hidden > 0 {
        writeln!(
            out,
            "  ... and {} more. {hint}",
            format_count(hidden as u64)
        )?;
    }
    Ok(())
}

fn files(n: u64) -> String {
    format!(
        "{} {}",
        format_count(n),
        if n == 1 { "file" } else { "files" }
    )
}

fn counted(n: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        format_count(n as u64),
        if n == 1 { one } else { many }
    )
}
