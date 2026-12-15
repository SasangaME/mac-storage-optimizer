//! `mso`: command-line front end for Mac Storage Optimizer.
//!
//! The CLI tests the core layer before the GUI exists. It uses only the public API of
//! `mso-core`.

mod clean;
mod report;
mod review;

use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use mso_core::classifier::{self, Category, CategorySet, ClassifyOptions, Item};
use mso_core::cleaner::trash::{FolderTrash, SystemTrash, Trash};
use mso_core::cleaner::{
    self, CleanProgress, CleanRequest, CleanerOptions, Confirmation, Method, Plan,
};
use mso_core::duplicates::{self, DuplicateOptions, DuplicateProgress, Duplicates};
use mso_core::index::{EntryId, Index};
use mso_core::scanner::{self, CancelToken, Progress, Scan, ScanOptions};
use mso_core::units::parse_size;

use crate::report::format_count;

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
    /// Move files or folders to the Trash, or remove them permanently. Shows the plan and
    /// asks for a confirmation first. Protected paths are never removed.
    Remove(RemoveArgs),
    /// Scan, then remove all items of the categories that you give. Shows the plan and asks
    /// for a confirmation first.
    Clean(CleanArgs),
    /// Remove the items in the Trash permanently. Asks for two confirmations.
    EmptyTrash(EmptyTrashArgs),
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

    #[command(flatten)]
    rules: RuleArgs,

    /// The number of items to show in each category.
    #[arg(short = 'n', long, default_value_t = 10)]
    top: usize,

    /// The home folder for the rules. For tests.
    #[arg(long, hide = true)]
    home: Option<PathBuf>,
}

/// The options of the classifier rules, the same for `review` and `clean`.
#[derive(Debug, clap::Args)]
struct RuleArgs {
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

    /// The current time in Unix seconds, for the age rule. For tests.
    #[arg(long, hide = true)]
    now: Option<i64>,
}

#[derive(Debug, clap::Args)]
struct RemoveArgs {
    /// The files and folders to remove.
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<PathBuf>,

    #[command(flatten)]
    method: MethodArgs,

    #[command(flatten)]
    removal: RemovalArgs,

    /// Do not show progress while the items are removed.
    #[arg(short, long)]
    quiet: bool,
}

#[derive(Debug, clap::Args)]
struct CleanArgs {
    #[command(flatten)]
    common: CommonArgs,

    /// Remove all items of this category. Give it more than one time for more categories.
    /// The names are: large, old, duplicate, cache, developer, installer, device-backup,
    /// log. For the Trash, use `mso empty-trash`.
    #[arg(short, long = "category", value_name = "NAME", required = true)]
    categories: Vec<Category>,

    #[command(flatten)]
    rules: RuleArgs,

    #[command(flatten)]
    method: MethodArgs,

    #[command(flatten)]
    removal: RemovalArgs,
}

#[derive(Debug, clap::Args)]
struct EmptyTrashArgs {
    #[command(flatten)]
    removal: RemovalArgs,

    /// Do not show progress while the items are removed.
    #[arg(short, long)]
    quiet: bool,
}

/// How `remove` and `clean` remove the items.
#[derive(Debug, clap::Args)]
struct MethodArgs {
    /// Remove the items permanently, not to the Trash. Asks for a second confirmation.
    #[arg(long)]
    permanent: bool,

    /// Permanent removal is turned on. Until the app has settings, this flag is the setting.
    #[arg(long, hide = true)]
    allow_permanent: bool,

    /// Move the items into this folder, not into the Trash. For tests.
    #[arg(long, hide = true, value_name = "DIR")]
    trash_into: Option<PathBuf>,
}

/// Options for each command that removes.
#[derive(Debug, clap::Args)]
struct RemovalArgs {
    /// Show what will be removed, but change nothing.
    #[arg(long)]
    dry_run: bool,

    /// The number of items to show in each list.
    #[arg(short = 'n', long = "top", default_value_t = 20)]
    list: usize,

    /// The home folder: for the protected paths, the Trash, and the removal log. For tests.
    #[arg(long = "home", hide = true)]
    removal_home: Option<PathBuf>,

    /// The removal log. For tests.
    #[arg(long, hide = true)]
    log: Option<PathBuf>,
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
        // A question is open: nothing changes on the disk now, so stop at once.
        if clean::ASKING.load(Ordering::SeqCst) {
            eprintln!();
            std::process::exit(130);
        }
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
        Command::Remove(args) => run_remove(args, &cancel),
        Command::Clean(args) => run_clean(args, &cancel),
        Command::EmptyTrash(args) => run_empty_trash(args, &cancel),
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
    let Some(home) = home_folder(args.home.clone()) else {
        return ExitCode::FAILURE;
    };
    let Ok(found) = scan_and_classify(&args.common, &args.categories, &args.rules, &home, cancel)
    else {
        return ExitCode::FAILURE;
    };
    let view = review::View {
        top: args.top,
        categories: found.categories,
        duplicates_searched: found.dups.is_some(),
        issue_limit: issue_limit(&args.common),
    };
    let result = review::write(
        &mut io::stdout().lock(),
        &found.scan,
        &found.items,
        found.dups.as_ref(),
        &view,
    );
    finish(result, found.cancelled())
}

/// The result of [`scan_and_classify`].
struct Found {
    scan: Scan,
    items: Vec<Item>,
    dups: Option<Duplicates>,
    categories: CategorySet,
}

impl Found {
    fn cancelled(&self) -> bool {
        self.scan.cancelled || self.dups.as_ref().is_some_and(|d| d.cancelled)
    }
}

/// Scans, then runs the rules of `categories` (all if it is empty), and the duplicate finder
/// if the user asks for it.
fn scan_and_classify(
    common: &CommonArgs,
    asked: &[Category],
    rules: &RuleArgs,
    home: &Path,
    cancel: &CancelToken,
) -> Result<Found, ExitCode> {
    let mut categories: CategorySet = if asked.is_empty() {
        CategorySet::all()
    } else {
        asked.iter().copied().collect()
    };
    if rules.duplicates {
        categories.insert(Category::Duplicate);
    }
    // The search reads files, so it runs only if the user asks for it.
    let find_dups =
        categories.contains(Category::Duplicate) && (rules.duplicates || !asked.is_empty());

    let scan = scan_with_progress(common, cancel)?;

    let options = ClassifyOptions {
        home: home.to_path_buf(),
        large_limit: rules.large_limit,
        age_limit_days: rules.age,
        now: rules.now.unwrap_or_else(now),
        categories,
        ..ClassifyOptions::default()
    };
    let mut items = classifier::classify(&scan.index, &options);

    let dups = (find_dups && !scan.cancelled).then(|| {
        let dup_options = DuplicateOptions {
            threads: common.threads,
            ..DuplicateOptions::for_home(home)
        };
        find_duplicates_with_progress(&scan, &dup_options, cancel, common.quiet)
    });
    if let Some(d) = &dups {
        items.extend(classifier::duplicate_items(&d.groups, &options));
    }
    Ok(Found {
        scan,
        items,
        dups,
        categories,
    })
}

fn run_remove(args: RemoveArgs, cancel: &CancelToken) -> ExitCode {
    let Some(home) = home_folder(args.removal.removal_home.clone()) else {
        return ExitCode::FAILURE;
    };
    let Some(method) = method(&args.method) else {
        return ExitCode::FAILURE;
    };
    let options = cleaner_options(&home, &args.removal, args.method.allow_permanent);
    let request = CleanRequest {
        paths: args.paths.iter().map(|p| absolute(p)).collect(),
        method,
    };
    let plan = cleaner::plan(&request, &options, cancel);
    let view = clean::View {
        top: args.removal.list,
        issue_limit: usize::MAX,
    };
    let trash = trash(&args.method);
    confirm_and_execute(
        &plan,
        &options,
        trash.as_ref(),
        &args.removal,
        &view,
        args.quiet,
        cancel,
    )
}

fn run_clean(args: CleanArgs, cancel: &CancelToken) -> ExitCode {
    let Some(home) = home_folder(args.removal.removal_home.clone()) else {
        return ExitCode::FAILURE;
    };
    let Some(method) = method(&args.method) else {
        return ExitCode::FAILURE;
    };
    let options = cleaner_options(&home, &args.removal, args.method.allow_permanent);
    let Ok(found) = scan_and_classify(&args.common, &args.categories, &args.rules, &home, cancel)
    else {
        return ExitCode::FAILURE;
    };

    let mut out = io::stdout().lock();
    let result = report::header(&mut out, &found.scan).and_then(|()| {
        report::issues(
            &mut out,
            "Paths that could not be read",
            &found.scan.issues,
            issue_limit(&args.common),
        )
    });
    if let Some(d) = &found.dups {
        let result = report::issues(
            &mut out,
            "Files that could not be compared",
            &d.issues,
            issue_limit(&args.common),
        );
        if result.is_err() {
            return finish(result, false);
        }
    }
    if result.is_err() || found.cancelled() {
        let result = result.and_then(|()| {
            writeln!(
                out,
                "\nThe scan was stopped, so nothing was planned or changed."
            )
        });
        return finish(result, true);
    }
    if args.categories.contains(&Category::Trash) {
        let _ = writeln!(
            out,
            "\nThe Trash is not cleaned with `mso clean`. Use `mso empty-trash`."
        );
    }
    let _ = writeln!(out);
    drop(out);

    let paths = selected_paths(&found.scan.index, &found.items, &options.trash_folder);
    let request = CleanRequest { paths, method };
    let plan = cleaner::plan(&request, &options, cancel);
    let view = clean::View {
        top: args.removal.list,
        issue_limit: issue_limit(&args.common),
    };
    let trash = trash(&args.method);
    confirm_and_execute(
        &plan,
        &options,
        trash.as_ref(),
        &args.removal,
        &view,
        args.common.quiet,
        cancel,
    )
}

fn run_empty_trash(args: EmptyTrashArgs, cancel: &CancelToken) -> ExitCode {
    let Some(home) = home_folder(args.removal.removal_home.clone()) else {
        return ExitCode::FAILURE;
    };
    // Emptying the Trash does not need the permanent-removal setting (FR-18), but it always
    // needs the second confirmation.
    let options = cleaner_options(&home, &args.removal, false);
    let plan = cleaner::empty_trash_plan(&options, cancel);
    let view = clean::View {
        top: args.removal.list,
        issue_limit: usize::MAX,
    };
    confirm_and_execute(
        &plan,
        &options,
        &SystemTrash,
        &args.removal,
        &view,
        args.quiet,
        cancel,
    )
}

/// The paths of all items (FR-23), each one time. An item inside a different selected item,
/// or inside the Trash folder, is not included: the upper item contains it.
fn selected_paths(index: &Index, items: &[Item], trash_folder: &Path) -> Vec<PathBuf> {
    let selected: HashSet<EntryId> = items
        .iter()
        .filter(|i| i.category != Category::Trash)
        .map(|i| i.id)
        .collect();
    let trash = index.find(trash_folder);
    let mut ids: Vec<EntryId> = selected
        .iter()
        .copied()
        .filter(|&id| {
            let mut parent = index.get(id).and_then(|e| e.parent());
            while let Some(p) = parent {
                if selected.contains(&p) || Some(p) == trash {
                    return false;
                }
                parent = index.get(p).and_then(|e| e.parent());
            }
            Some(id) != trash
        })
        .collect();
    let size = |id: &EntryId| index.get(*id).map_or(0, |e| e.size());
    ids.sort_by(|a, b| size(b).cmp(&size(a)).then(a.cmp(b)));
    ids.into_iter().filter_map(|id| index.path(id)).collect()
}

/// Shows the plan, asks the user, and removes. The exit code is 1 if a path of the request
/// was not removed, and 130 if the user stopped the work.
fn confirm_and_execute(
    plan: &Plan,
    options: &CleanerOptions,
    trash: &dyn Trash,
    removal: &RemovalArgs,
    view: &clean::View,
    quiet: bool,
    cancel: &CancelToken,
) -> ExitCode {
    let not_all = if plan.refused.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    {
        let mut out = io::stdout().lock();
        let mut result = clean::write_plan(&mut out, plan, view);
        if plan.cancelled {
            return finish(result, true);
        }
        if result.is_ok() {
            result = if plan.items.is_empty() {
                writeln!(out, "\nNothing to remove.")
            } else if removal.dry_run {
                writeln!(out, "\nDry run. Nothing was changed.")
            } else {
                out.flush()
            };
        }
        if result.is_err() || plan.items.is_empty() || removal.dry_run {
            return match finish(result, false) {
                code if code == ExitCode::SUCCESS => not_all,
                code => code,
            };
        }
    }

    let permanent = match clean::confirm(plan) {
        Ok(clean::Answer::Yes(p)) => p,
        Ok(clean::Answer::No) => {
            println!("\nNothing was removed.");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("mso: cannot read the answer: {e}");
            println!("\nNothing was removed.");
            return ExitCode::FAILURE;
        }
    };
    let confirmation = Confirmation {
        files: plan.files,
        bytes: plan.bytes,
    };

    // The Trash is not `Sync`, so the removal runs on this thread, and a second thread shows
    // the progress.
    let (tx, rx) = mpsc::channel::<CleanProgress>();
    let show = !quiet && io::stderr().is_terminal();
    let result = thread::scope(|s| {
        s.spawn(move || {
            for p in rx {
                if show {
                    let line = format!(
                        "Removing {} of {}  {}",
                        format_count(p.done as u64 + 1),
                        format_count(p.total as u64),
                        p.current.display()
                    );
                    progress(&line.chars().take(terminal_width() - 1).collect::<String>());
                }
            }
            if show {
                progress("");
            }
        });
        let result = cleaner::execute(
            plan,
            confirmation,
            permanent,
            options,
            trash,
            cancel,
            Some(&tx),
        );
        drop(tx);
        result
    });
    let report = match result {
        Ok(report) => report,
        Err(e) => {
            eprintln!("mso: nothing was removed: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = clean::write_report(
        &mut io::stdout().lock(),
        plan,
        &report,
        &options.log_path,
        view,
    );
    match finish(result, report.cancelled) {
        code if code != ExitCode::SUCCESS => code,
        _ if !report.failed.is_empty() || report.log_error.is_some() => ExitCode::FAILURE,
        _ => not_all,
    }
}

/// The removal method. `None`, with a message, if `--permanent` is not allowed (FR-31).
fn method(args: &MethodArgs) -> Option<Method> {
    if !args.permanent {
        return Some(Method::Trash);
    }
    if !args.allow_permanent {
        eprintln!(
            "mso: permanent removal is not turned on. Without --permanent, the items go to \
             the Trash, and you can get them back."
        );
        return None;
    }
    Some(Method::Permanent)
}

fn cleaner_options(home: &Path, removal: &RemovalArgs, allow_permanent: bool) -> CleanerOptions {
    let mut options = CleanerOptions::for_home(home);
    options.allow_permanent = allow_permanent;
    if let Some(log) = &removal.log {
        options.log_path = absolute(log);
    }
    options
}

fn trash(args: &MethodArgs) -> Box<dyn Trash> {
    match &args.trash_into {
        Some(dir) => Box::new(FolderTrash::new(absolute(dir))),
        None => Box::new(SystemTrash),
    }
}

/// The home folder, canonical, because the index and the cleaner use canonical paths.
fn home_folder(given: Option<PathBuf>) -> Option<PathBuf> {
    let Some(home) = given.or_else(std::env::home_dir) else {
        eprintln!("mso: the home folder is not known");
        return None;
    };
    Some(std::fs::canonicalize(&home).unwrap_or(home))
}

/// `path` as an absolute path. A `..` before the last name is resolved with the real path
/// of the parent folder. The last name is kept, so a symbolic link stays a link. If this is
/// not possible, the path is returned as it is, and the protected check refuses it.
fn absolute(path: &Path) -> PathBuf {
    let Ok(abs) = std::path::absolute(path) else {
        return path.to_path_buf();
    };
    if !abs.components().any(|c| c == Component::ParentDir) {
        return abs;
    }
    match (abs.parent(), abs.file_name()) {
        (Some(parent), Some(name))
            if abs.components().next_back() != Some(Component::ParentDir) =>
        {
            std::fs::canonicalize(parent).map_or(abs.clone(), |p| p.join(name))
        }
        _ => abs,
    }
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
