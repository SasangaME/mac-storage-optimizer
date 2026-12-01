# Mac Storage Optimizer — Benchmarks

> This document uses ASD-STE100 Simplified Technical English. Sentences are short, use the active voice, and give one idea each.

## 1. About this document

This document gives the speed and the memory of the scanner. It compares these values with two requirements in [requirements.md](requirements.md):

- **NFR-2.** A scan of a home folder with approximately 1 million files must be complete in less than 60 seconds.
- **NFR-4.** A scan of 1 million files must use less than approximately 500 MB of memory.

## 2. Tools

Two examples in the `core` crate measure the scanner.

| Tool | Function |
|------|----------|
| `bench` | Scans a path one time or more. Shows the number of files and folders, the time of each run, and the peak memory. Compares the values with NFR-2 and NFR-4, and shows PASS or FAIL. If the scan does not meet a limit, the tool stops with an error. |
| `make_tree` | Makes a synthetic folder tree. The default tree has 1,000,000 files in approximately 83,000 folders. The maximum depth is 8 levels. Most files are empty, thus the tree uses little disk space. The tool makes the same tree each time. |

### 2.1 Measure a home folder

1. Build and start the `bench` tool. Do three runs:

   ```sh
   cargo run --release -p mso-core --example bench -- --runs 3
   ```

### 2.2 Measure a synthetic tree

1. Make the synthetic tree:

   ```sh
   cargo run --release -p mso-core --example make_tree -- /tmp/tree1m
   ```

2. Start the `bench` tool on the tree. Do three runs:

   ```sh
   cargo run --release -p mso-core --example bench -- /tmp/tree1m --runs 3
   ```

3. Remove the tree:

   ```sh
   rm -rf /tmp/tree1m
   ```

Use the release build for all measurements. The debug build is much slower.

### 2.3 How the tools measure

- **Time.** The tool measures the time of the call to `scanner::scan`. This time does not include the start of the process.
- **Memory.** The tool reads the peak resident set size of the process (`getrusage`). This value includes the index, the worker threads, and the scanner state.
- **Runs.** The tool removes the index of one run from memory before the next run starts. Thus the peak memory is the peak of one scan.
- **Cache.** If the file system metadata is not in the cache, the first run reads it from the disk. The next runs then find most of the metadata in the cache.
- **Cold scan.** To measure a scan with no metadata in the cache, run `sudo purge`. Then start the `bench` tool with `--runs 1`.
- **Values for 1 million entries.** The tool also calculates the time and the memory for 1 million entries. Thus you can compare a scan of a different size with the limits. The calculation is linear, thus the values are approximate.

## 3. Results

**Date:** 2026-12-02.
**Computer:** MacBook with Apple M4 (10 cores), 16 GB memory, internal SSD (APFS).
**Build:** release.
**Threads:** all cores (the default).

### 3.1 Real home folder

| Run | Files | Folders | Size | Paths not read | Time |
|----:|------:|--------:|-----:|---------------:|-----:|
| 1 | 1,086,246 | 136,851 | 99.9 GB | 142 | 10.85 s |
| 2 | 1,086,246 | 136,851 | 99.9 GB | 142 | 11.06 s |
| 3 | 1,086,246 | 136,851 | 99.9 GB | 142 | 10.63 s |

- **Entries:** 1,223,097.
- **Peak memory:** 183 MB.
- **Values for 1 million entries:** 8.9 s and 149 MB.

The scanner did not read 142 paths. These paths are protected folders of macOS, for example `~/Library/Mail` and `~/Library/Safari`. The terminal did not have Full Disk Access. With Full Disk Access, the scan finds more files.

### 3.2 Synthetic tree

| Run | Files | Folders | Paths not read | Time |
|----:|------:|--------:|---------------:|-----:|
| 1 | 1,000,000 | 83,334 | 0 | 5.66 s |
| 2 | 1,000,000 | 83,334 | 0 | 6.48 s |
| 3 | 1,000,000 | 83,334 | 0 | 6.08 s |

- **Entries:** 1,083,334.
- **Peak memory:** 166 MB.

The scan of the synthetic tree is faster than the scan of the home folder. The files in the synthetic tree have no APFS clone data. Also, its folders are smaller.

### 3.3 Number of threads

This table shows one run on the synthetic tree for each number of threads.

| Threads | Time | Peak memory |
|--------:|-----:|------------:|
| 1 | 22.69 s | 132 MB |
| 2 | 14.95 s | 133 MB |
| 4 | 10.16 s | 114 MB |
| 10 (all cores) | 5.66 s | 166 MB |

More threads make the scan faster (FR-6). With all cores, the scan uses the most memory. The cause is that more directory lists are in the queue at the same time.

## 4. Comparison with the requirements

| Requirement | Limit | Home folder | Synthetic tree | Result |
|-------------|------:|------------:|---------------:|:------:|
| NFR-2 (time) | 60 s | 10.85 s | 5.66 s | Pass |
| NFR-4 (memory) | 500 MB | 183 MB | 166 MB | Pass |

The scanner meets NFR-2 and NFR-4. The time is less than 20% of the limit. The memory is less than 40% of the limit.

## 5. Limits of these results

- All runs had metadata in the cache. We did not measure a cold scan. The command `sudo purge` must have an administrator password.
- We did not measure on an Intel Mac. We did not measure on a hard disk drive. NFR-2 applies only to Apple silicon and an SSD.
- The values are for the scanner and the index only. The classifier (M2) and the GUI (M5) will use more memory. Measure again when these parts are complete.
