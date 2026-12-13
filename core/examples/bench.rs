//! Measures the time and the memory of a scan, and compares them with the limits.
//!
//! ```sh
//! cargo run --release -p mso-core --example bench -- [PATH] [--runs N] [--threads N] [--duplicates]
//! ```
//!
//! After each scan, the tool also runs the classifier and measures its time. With
//! `--duplicates`, it also runs the duplicate finder and measures its time. The home folder
//! of the user is the home folder for the rules.
//!
//! `PATH` is the home folder if not given. Each run is a full scan. The peak memory is the
//! peak resident set size of the process over all runs. The index of a run is dropped
//! before the next run starts, so the peak is that of the largest single scan.
//!
//! The first run reads the file system metadata from the disk if it is not in the cache.
//! The next runs usually find it in the cache. To measure a cold scan, run `sudo purge`
//! first and use `--runs 1`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use mso_core::classifier::{ClassifyOptions, classify};
use mso_core::duplicates::{DuplicateOptions, find_duplicates};
use mso_core::index::EntryKind;
use mso_core::scanner::{CancelToken, ScanOptions, scan};

/// A scan of approximately 1 million files takes less than 60 seconds.
const NFR2_LIMIT: Duration = Duration::from_secs(60);
/// A scan of approximately 1 million files uses less than approximately 500 MB.
const NFR4_LIMIT: u64 = 500_000_000;
/// The number of entries that the two limits refer to.
const NFR_ENTRIES: f64 = 1_000_000.0;

fn main() -> ExitCode {
    let mut path = None;
    let mut runs = 3usize;
    let mut threads = 0usize;
    let mut duplicates = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut number = |name: &str| -> usize {
            args.next()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| panic!("{name} needs a number"))
        };
        match arg.as_str() {
            "--runs" => runs = number("--runs").max(1),
            "--threads" => threads = number("--threads"),
            "--duplicates" => duplicates = true,
            _ => path = Some(PathBuf::from(arg)),
        }
    }
    let Some(root) = path.or_else(std::env::home_dir) else {
        eprintln!("bench: no path given, and the home folder is not known");
        return ExitCode::FAILURE;
    };
    let options = ScanOptions {
        threads,
        ..ScanOptions::default()
    };
    let base_rss = peak_rss();

    println!("Path      {}", root.display());
    println!(
        "Threads   {}",
        if threads == 0 {
            "all cores".into()
        } else {
            threads.to_string()
        }
    );
    println!();
    println!(
        "{:>4}  {:>10}  {:>10}  {:>9}  {:>8}  {:>9}  {:>11}  {:>6}  {:>9}",
        "run", "files", "folders", "size GB", "issues", "time s", "classify ms", "items", "dups s"
    );
    let classify_options = ClassifyOptions::default();
    let dup_options = DuplicateOptions {
        threads,
        ..DuplicateOptions::default()
    };

    let mut times = Vec::with_capacity(runs);
    let mut entries = 0usize;
    for run in 1..=runs {
        let result = match scan(&root, &options, &CancelToken::new(), None) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("bench: {e}");
                return ExitCode::FAILURE;
            }
        };
        let index = &result.index;
        let dirs = index
            .iter()
            .filter(|(_, e)| e.kind() == EntryKind::Dir)
            .count();
        entries = index.entry_count();

        let started = Instant::now();
        let items = classify(index, &classify_options);
        let classify_time = started.elapsed();
        let dups = duplicates.then(|| {
            let d = find_duplicates(index, &dup_options, &CancelToken::new(), None);
            format!("{:.2}", d.elapsed.as_secs_f64())
        });

        println!(
            "{run:>4}  {:>10}  {:>10}  {:>9.1}  {:>8}  {:>9.2}  {:>11.1}  {:>6}  {:>9}",
            entries - dirs,
            dirs,
            index.total_size() as f64 / 1e9,
            result.issues.len(),
            result.elapsed.as_secs_f64(),
            classify_time.as_secs_f64() * 1e3,
            items.len(),
            dups.as_deref().unwrap_or("-")
        );
        times.push(result.elapsed);
    }

    let peak = peak_rss();
    let best = *times.iter().min().unwrap();
    let first = times[0];
    let scale = NFR_ENTRIES / entries.max(1) as f64;
    let per_million_time = first.mul_f64(scale);
    let per_million_mem = (peak.saturating_sub(base_rss)) as f64 * scale;

    println!();
    println!("Entries          {entries}");
    println!("First run        {:.2} s", first.as_secs_f64());
    println!("Best run         {:.2} s", best.as_secs_f64());
    println!(
        "Peak memory      {:.0} MB (process start: {:.0} MB)",
        peak as f64 / 1e6,
        base_rss as f64 / 1e6
    );
    println!(
        "Per 1M entries   {:.1} s, {:.0} MB",
        per_million_time.as_secs_f64(),
        per_million_mem / 1e6
    );
    println!();
    let nfr2 = first < NFR2_LIMIT && per_million_time < NFR2_LIMIT;
    let nfr4 = peak < NFR4_LIMIT && (per_million_mem as u64) < NFR4_LIMIT;
    println!("NFR-2 (< 60 s)   {}", if nfr2 { "PASS" } else { "FAIL" });
    println!("NFR-4 (< 500 MB) {}", if nfr4 { "PASS" } else { "FAIL" });
    if (entries as f64) < NFR_ENTRIES * 0.5 {
        println!(
            "Note: the scan has far fewer than 1 million entries. The per-1M values are linear estimates."
        );
    }

    if nfr2 && nfr4 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The peak resident set size of this process, in bytes.
fn peak_rss() -> u64 {
    // SAFETY: `getrusage` writes only into `usage`.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let max = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    // macOS gives bytes. Linux gives kilobytes.
    if cfg!(target_os = "macos") {
        max
    } else {
        max * 1024
    }
}
