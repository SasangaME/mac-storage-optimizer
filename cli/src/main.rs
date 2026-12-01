//! `mso`: command-line front end for Mac Storage Optimizer.
//!
//! The CLI tests the core layer before the GUI exists. It uses only the public API of
//! `mso-core`.

mod report;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;

use clap::{Parser, Subcommand};
use mso_core::scanner::{self, CancelToken, Progress, ScanOptions};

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
}

#[derive(Debug, clap::Args)]
struct ScanArgs {
    /// The folder, file, or volume to scan. The default is the home folder.
    path: Option<PathBuf>,

    /// The number of files and the number of folders to show.
    #[arg(short = 'n', long, default_value_t = 20)]
    top: usize,

    /// Show only the largest files.
    #[arg(long, conflicts_with = "dirs_only")]
    files_only: bool,

    /// Show only the largest folders.
    #[arg(long)]
    dirs_only: bool,

    /// Also enter folders on other volumes (FR-5).
    #[arg(long)]
    cross_volumes: bool,

    /// The number of worker threads. 0 uses the number of CPU cores.
    #[arg(long, default_value_t = 0)]
    threads: usize,

    /// Do not show progress while the scan runs.
    #[arg(short, long)]
    quiet: bool,

    /// Show every path that the scan could not read, not only the first ones.
    #[arg(long)]
    all_issues: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Scan(args) => run_scan(args),
    }
}

fn run_scan(args: ScanArgs) -> ExitCode {
    let Some(root) = args.path.clone().or_else(std::env::home_dir) else {
        eprintln!("mso: no path given, and the home folder is not known");
        return ExitCode::FAILURE;
    };

    // FR-7: the first Ctrl-C stops the scan and shows the partial result. A second one exits.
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

    let options = ScanOptions {
        threads: args.threads,
        one_volume: !args.cross_volumes,
        ..ScanOptions::default()
    };

    // The scan runs on its own thread. This thread shows the progress (FR-6).
    let (tx, rx) = mpsc::channel::<Progress>();
    let scan_thread = {
        let root = root.clone();
        let cancel = cancel.clone();
        thread::spawn(move || scanner::scan(&root, &options, &cancel, Some(&tx)))
    };

    let show_progress = !args.quiet && io::stderr().is_terminal();
    for p in rx {
        if show_progress {
            let line = report::progress_line(&p, terminal_width());
            let mut err = io::stderr().lock();
            let _ = write!(err, "\r\x1b[2K{line}");
            let _ = err.flush();
        }
    }
    if show_progress {
        eprint!("\r\x1b[2K");
    }

    let scan = match scan_thread.join() {
        Ok(Ok(scan)) => scan,
        Ok(Err(e)) => {
            eprintln!("mso: {e}");
            return ExitCode::FAILURE;
        }
        Err(_) => {
            eprintln!("mso: the scan stopped because of an internal error");
            return ExitCode::FAILURE;
        }
    };

    let view = report::View {
        top: args.top,
        files: !args.dirs_only,
        dirs: !args.files_only,
        issue_limit: if args.all_issues { usize::MAX } else { 20 },
    };
    let mut out = io::stdout().lock();
    if let Err(e) = report::write(&mut out, &scan, &view) {
        // A closed pipe (for example `mso scan | head`) is not an error for the user.
        if e.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("mso: {e}");
            return ExitCode::FAILURE;
        }
    }

    if scan.cancelled {
        ExitCode::from(130)
    } else {
        ExitCode::SUCCESS
    }
}

/// The width of the terminal, from `COLUMNS`, or 80.
fn terminal_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse().ok())
        .filter(|&w| w > 20)
        .unwrap_or(80)
}
