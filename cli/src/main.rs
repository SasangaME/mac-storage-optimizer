//! `mso`: command-line front end for Mac Storage Optimizer.
//!
//! The CLI tests the core layer before the GUI exists. It uses only the public API of
//! `mso-core`.

mod report;
mod review;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use mso_core::classifier::{self, Category, CategorySet, ClassifyOptions};
use mso_core::duplicates::{self, DuplicateOptions, DuplicateProgress};
use mso_core::scanner::{self, CancelToken, Progress, Scan, ScanOptions};
use mso_core::units::parse_size;

#[derive(Debug, Parser)]
#[command(name = "mso", version, about = "Find what uses the space on your Mac.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Scan a folder or volume and show the largest files and folders.
    Scan(ScanArgs),
    /// Scan, then show the items of each category (caches, large files, logs, ...) and the
    /// reason for each item.
    Review(ReviewArgs),
}

/// Options for the scan, the same for each command.
#[derive(Debug, clap::Args)]
struct CommonArgs {
    /// The folder, file, or volume to scan. The default is the home folder.
    path: Option<PathBuf>,

    /// Also enter folders on other volumes.
    #[arg(long)]
    cross_volumes: bool,

    /// The number of worker threads. 0 uses the number of CPU cores.
    #[arg(long, default_value_t = 0)]
    threads: usize,

    /// Do not show progress while the scan runs.
    #[arg(short, long)]
    quiet: bool,

    /// Show every path that could not be read, not only the first ones.
    #[arg(long)]
    all_issues: bool,
}

#[derive(Debug, clap::Args)]
struct ScanArgs {
    #[command(flatten)]
    common: CommonArgs,

    /// The number of files and the number of folders to show.
    #[arg(short = 'n', long, default_value_t = 20)]
    top: usize,

    /// Show only the largest files.
    #[arg(long, conflicts_with = "dirs_only")]
    files_only: bool,

    /// Show only the largest folders.
    #[arg(long)]
    dirs_only: bool,
}

#[derive(Debug, clap::Args)]
struct ReviewArgs {
    #[command(flatten)]
    common: CommonArgs,

    /// Show only this category. Give it more than one time for more categories.
    /// The names are: large, old, duplicate, cache, developer, installer, device-backup,
    /// log, trash.
    #[arg(short, long = "category", value_name = "NAME")]
    categories: Vec<Category>,

    /// A file of this size or more is large, for example 1GB or 750MB.
    #[arg(long, value_name = "SIZE", value_parser = size_arg, default_value = "500MB")]
    large_limit: u64,

    /// A file is old if nobody opened or changed it for this period, for example 1y, 6m,
    /// 2w, or 90d.
    #[arg(long, value_name = "PERIOD", value_parser = age_arg, default_value = "1y")]
    age: u32,

    /// Also find files with the same contents. This reads the files, so it takes longer.
    /// `--category duplicate` also turns it on.
    #[arg(long)]
    duplicates: bool,

    /// The number of items to show in each category.
    #[arg(short = 'n', long, default_value_t = 10)]
    top: usize,

    /// The home folder for the rules. For tests.
    #[arg(long, hide = true)]
    home: Option<PathBuf>,

    /// The current time in Unix seconds, for the age rule. For tests.
    #[arg(long, hide = true)]
    now: Option<i64>,
}

fn size_arg(text: &str) -> Result<u64, String> {
    parse_size(text).ok_or_else(|| format!("{text:?} is not a size. Examples: 500MB, 1.5GB"))
}

/// A period as a number of days: `90d`, `2w`, `6m` (30 days each), or `1y` (365 days).
/// A number without a unit is days.
fn age_arg(text: &str) -> Result<u32, String> {
    let error = || format!("{text:?} is not a period. Examples: 1y, 6m, 2w, 90d");
    let text = text.trim();
    let (number, days) = match text.char_indices().last() {
        Some((i, 'd' | 'D')) => (&text[..i], 1),
        Some((i, 'w' | 'W')) => (&text[..i], 7),
        Some((i, 'm' | 'M')) => (&text[..i], 30),
        Some((i, 'y' | 'Y')) => (&text[..i], 365),
        _ => (text, 1),
    };
    let n: u32 = number.trim().parse().map_err(|_| error())?;
    n.checked_mul(days).ok_or_else(error)
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // The first Ctrl-C stops the work and shows the partial result. A second one exits.
    let cancel = CancelToken::new();
    let handler_token = cancel.clone();
    if let Err(e) = ctrlc::set_handler(move || {
        if handler_token.is_cancelled() {
            std::process::exit(130);
        }
        handler_token.cancel();
    }) {
        eprintln!("mso: cannot install the Ctrl-C handler: {e}");
    }

    match cli.command {
        Command::Scan(args) => run_scan(args, &cancel),
        Command::Review(args) => run_review(args, &cancel),
    }
}

fn run_scan(args: ScanArgs, cancel: &CancelToken) -> ExitCode {
    let scan = match scan_with_progress(&args.common, cancel) {
        Ok(scan) => scan,
        Err(code) => return code,
    };
    let view = report::View {
        top: args.top,
        files: !args.dirs_only,
        dirs: !args.files_only,
        issue_limit: issue_limit(&args.common),
    };
    let result = report::write(&mut io::stdout().lock(), &scan, &view);
    finish(result, scan.cancelled)
}

fn run_review(args: ReviewArgs, cancel: &CancelToken) -> ExitCode {
    let Some(home) = args.home.clone().or_else(std::env::home_dir) else {
        eprintln!("mso: the home folder is not known");
        return ExitCode::FAILURE;
    };
    // The index has canonical paths, so the rules need a canonical home folder.
    let home = std::fs::canonicalize(&home).unwrap_or(home);

    let mut categories: CategorySet = if args.categories.is_empty() {
        CategorySet::all()
    } else {
        args.categories.iter().copied().collect()
    };
    if args.duplicates {
        categories.insert(Category::Duplicate);
    }
    // The search reads files, so it runs only if the user asks for it.
    let find_dups = categories.contains(Category::Duplicate)
        && (args.duplicates || !args.categories.is_empty());

    let scan = match scan_with_progress(&args.common, cancel) {
        Ok(scan) => scan,
        Err(code) => return code,
    };

    let options = ClassifyOptions {
        home: home.clone(),
        large_limit: args.large_limit,
        age_limit_days: args.age,
        now: args.now.unwrap_or_else(now),
        categories,
        ..ClassifyOptions::default()
    };
    let mut items = classifier::classify(&scan.index, &options);

    let dups = (find_dups && !scan.cancelled).then(|| {
        let dup_options = DuplicateOptions {
            threads: args.common.threads,
            ..DuplicateOptions::for_home(&home)
        };
        find_duplicates_with_progress(&scan, &dup_options, cancel, args.common.quiet)
    });
    if let Some(d) = &dups {
        items.extend(classifier::duplicate_items(&d.groups, &options));
    }

    let view = review::View {
        top: args.top,
        categories,
        duplicates_searched: dups.is_some(),
        issue_limit: issue_limit(&args.common),
    };
    let result = review::write(
        &mut io::stdout().lock(),
        &scan,
        &items,
        dups.as_ref(),
        &view,
    );
    let cancelled = scan.cancelled || dups.as_ref().is_some_and(|d| d.cancelled);
    finish(result, cancelled)
}

/// Runs the scan on its own thread, and shows the progress on this thread.
fn scan_with_progress(args: &CommonArgs, cancel: &CancelToken) -> Result<Scan, ExitCode> {
    let Some(root) = args.path.clone().or_else(std::env::home_dir) else {
        eprintln!("mso: no path given, and the home folder is not known");
        return Err(ExitCode::FAILURE);
    };
    let options = ScanOptions {
        threads: args.threads,
        one_volume: !args.cross_volumes,
        ..ScanOptions::default()
    };

    let (tx, rx) = mpsc::channel::<Progress>();
    let scan_thread = {
        let cancel = cancel.clone();
        thread::spawn(move || scanner::scan(&root, &options, &cancel, Some(&tx)))
    };
    let show = !args.quiet && io::stderr().is_terminal();
    for p in rx {
        if show {
            progress(&report::progress_line(&p, terminal_width()));
        }
    }
    if show {
        progress("");
    }

    match scan_thread.join() {
        Ok(Ok(scan)) => Ok(scan),
        Ok(Err(e)) => {
            eprintln!("mso: {e}");
            Err(ExitCode::FAILURE)
        }
        Err(_) => {
            eprintln!("mso: the scan stopped because of an internal error");
            Err(ExitCode::FAILURE)
        }
    }
}

/// Runs the duplicate finder on its own thread, and shows the progress on this thread.
fn find_duplicates_with_progress(
    scan: &Scan,
    options: &DuplicateOptions,
    cancel: &CancelToken,
    quiet: bool,
) -> duplicates::Duplicates {
    let (tx, rx) = mpsc::channel::<DuplicateProgress>();
    let show = !quiet && io::stderr().is_terminal();
    thread::scope(|s| {
        let finder =
            s.spawn(move || duplicates::find_duplicates(&scan.index, options, cancel, Some(&tx)));
        for p in rx {
            if show {
                progress(&review::duplicate_progress_line(&p));
            }
        }
        if show {
            progress("");
        }
        finder.join().expect("the duplicate finder does not panic")
    })
}

/// Replaces the progress line on stderr. An empty line clears it.
fn progress(line: &str) {
    let mut err = io::stderr().lock();
    let _ = write!(err, "\r\x1b[2K{line}");
    let _ = err.flush();
}

fn issue_limit(args: &CommonArgs) -> usize {
    if args.all_issues { usize::MAX } else { 20 }
}

/// The exit code after the report: 130 if the user stopped the work.
fn finish(result: io::Result<()>, cancelled: bool) -> ExitCode {
    if let Err(e) = result {
        // A closed pipe (for example `mso scan | head`) is not an error for the user.
        if e.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("mso: {e}");
            return ExitCode::FAILURE;
        }
    }
    if cancelled {
        ExitCode::from(130)
    } else {
        ExitCode::SUCCESS
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The width of the terminal, from `COLUMNS`, or 80.
fn terminal_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse().ok())
        .filter(|&w| w > 20)
        .unwrap_or(80)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        assert_eq!(age_arg("1y"), Ok(365));
        assert_eq!(age_arg("6m"), Ok(180));
        assert_eq!(age_arg("2W"), Ok(14));
        assert_eq!(age_arg("90d"), Ok(90));
        assert_eq!(age_arg("45"), Ok(45));
        for bad in ["", "y", "1.5y", "-1d", "1x", "99999999999y"] {
            assert!(age_arg(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
