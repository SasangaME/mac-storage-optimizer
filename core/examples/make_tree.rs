//! Makes a synthetic folder tree for the benchmark (NFR-2, NFR-4).
//!
//! ```sh
//! cargo run --release -p mso-core --example make_tree -- PATH [--files N]
//! ```
//!
//! The tree has `N` files (default 1,000,000) and about one folder for each 12 files, a
//! ratio near that of a real home folder. Folders are up to 8 levels deep. Names have
//! different lengths, as real names do. Most files are empty, so the tree uses little disk
//! space. One file in 100 has 4 KB of data. The tree is the same for the same `N`.
//!
//! Remove the tree with `rm -rf PATH`.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

fn main() {
    let mut path = None;
    let mut files = 1_000_000u64;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--files" => {
                files = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--files needs a number")
            }
            _ => path = Some(PathBuf::from(arg)),
        }
    }
    let root = path.expect("usage: make_tree PATH [--files N]");
    if root.exists() {
        eprintln!("make_tree: {} exists. Remove it first.", root.display());
        std::process::exit(1);
    }
    fs::create_dir_all(&root).unwrap();

    // Plan the folders: a deterministic walk that gives each folder 0 to 6 subfolders.
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let target_dirs = (files / 12).max(1);
    let mut dirs: Vec<PathBuf> = vec![root.clone()];
    let mut depth: Vec<u8> = vec![0];
    let mut next = 0usize;
    while (dirs.len() as u64) < target_dirs {
        let parent = next % dirs.len();
        next += 1;
        if depth[parent] >= 8 {
            continue;
        }
        let n = rng.below(7);
        for _ in 0..n {
            let name = rng.name();
            dirs.push(dirs[parent].join(format!("{name}{}", dirs.len())));
            depth.push(depth[parent] + 1);
        }
    }
    for d in &dirs[1..] {
        fs::create_dir_all(d).unwrap();
    }

    // Spread the files over the folders, a few folders get many.
    let mut counts = vec![0u64; dirs.len()];
    for _ in 0..files {
        let i = if rng.below(10) == 0 {
            rng.below(dirs.len() as u64 / 50 + 1)
        } else {
            rng.below(dirs.len() as u64)
        };
        counts[i as usize] += 1;
    }

    let threads = thread::available_parallelism().map_or(4, |n| n.get());
    let jobs: Vec<(PathBuf, u64, u64)> = dirs
        .iter()
        .zip(&counts)
        .enumerate()
        .map(|(i, (d, &c))| (d.clone(), c, i as u64))
        .collect();
    thread::scope(|s| {
        for chunk in jobs.chunks(jobs.len().div_ceil(threads)) {
            s.spawn(move || {
                for (dir, count, seed) in chunk {
                    fill(dir, *count, *seed);
                }
            });
        }
    });
    println!(
        "{}: {} files in {} folders",
        root.display(),
        files,
        dirs.len()
    );
}

fn fill(dir: &Path, count: u64, seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
    let data = [0xABu8; 4096];
    for j in 0..count {
        let path = dir.join(format!(
            "{}{j}.{}",
            rng.name(),
            ["txt", "png", "json", "js", "dat"][rng.below(5) as usize]
        ));
        let body: &[u8] = if rng.below(100) == 0 { &data } else { &[] };
        fs::write(path, body).unwrap();
    }
}

/// A small deterministic random number generator (xorshift64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn name(&mut self) -> String {
        let len = 3 + self.below(20) as usize;
        (0..len)
            .map(|_| (b'a' + self.below(26) as u8) as char)
            .collect()
    }
}
