# Mac Storage Optimizer — Benchmarks

## 1. About this document

This document records the speed and the memory use of the scanner, the classifier, and the duplicate finder. We compare the results with two requirements in [requirements.md](requirements.md):

- **NFR-2.** A scan of a home folder with approximately 1 million files must be complete in less than 60 seconds.
- **NFR-4.** A scan of 1 million files must use less than approximately 500 MB of memory.

## 2. Tools

We use two examples in the `core` crate.

`bench` scans a path one or more times. For each run, it shows the number of files and folders and the time. At the end, it shows the peak memory and compares the results with NFR-2 and NFR-4. If a result is more than a limit, the tool shows FAIL and stops with an error. After each scan, `bench` also runs the classifier and shows its time and the number of items. With `--duplicates`, it also runs the duplicate finder and shows its time.

`make_tree` makes a synthetic folder tree: 1,000,000 files in approximately 83,000 folders, with a maximum depth of 8 levels. Most files are empty, so the tree uses little disk space. The tool makes the same tree each time.

Use the release build for all measurements. The debug build is much slower.

### 2.1 Measure a home folder

1. Build and start the `bench` tool, with three runs:

   ```sh
   cargo run --release -p mso-core --example bench -- --runs 3
   ```

2. To measure the duplicate finder too, add `--duplicates`:

   ```sh
   cargo run --release -p mso-core --example bench -- --runs 3 --duplicates
   ```

### 2.2 Measure a synthetic tree

1. Make the synthetic tree:

   ```sh
   cargo run --release -p mso-core --example make_tree -- /tmp/tree1m
   ```

2. Start the `bench` tool on the tree, with three runs:

   ```sh
   cargo run --release -p mso-core --example bench -- /tmp/tree1m --runs 3
   ```

3. Remove the tree:

   ```sh
   rm -rf /tmp/tree1m
   ```

### 2.3 How the tools measure

- The time is the time of the call to `scanner::scan`. It does not include the start of the process.
- The memory is the peak resident set size of the process, from `getrusage`. It includes the index, the worker threads, and the scanner state.
- The tool removes the index of one run from memory before the next run starts. The peak memory is then the peak of one scan.
- If the file system metadata is not in the cache, the first run reads it from the disk. The next runs find most of the metadata in the cache.
- To measure a cold scan, run `sudo purge` first. Then start `bench` with `--runs 1`.
- The tool also calculates the time and the memory for 1 million entries, so that you can compare a scan of a different size with the limits. This calculation is linear, so the values are approximate.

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

The scanner could not read 142 paths. These are folders that macOS protects, for example `~/Library/Mail` and `~/Library/Safari`. The terminal did not have Full Disk Access. With Full Disk Access, the scan finds more files.

### 3.2 Synthetic tree

| Run | Files | Folders | Paths not read | Time |
|----:|------:|--------:|---------------:|-----:|
| 1 | 1,000,000 | 83,334 | 0 | 5.66 s |
| 2 | 1,000,000 | 83,334 | 0 | 6.48 s |
| 3 | 1,000,000 | 83,334 | 0 | 6.08 s |

- **Entries:** 1,083,334.
- **Peak memory:** 166 MB.

The synthetic tree is faster to scan than the home folder. Its files have no APFS clone data, and its folders are smaller.

### 3.3 Number of threads

This table shows one run on the synthetic tree for each number of threads.

| Threads | Time | Peak memory |
|--------:|-----:|------------:|
| 1 | 22.69 s | 132 MB |
| 2 | 14.95 s | 133 MB |
| 4 | 10.16 s | 114 MB |
| 10 (all cores) | 5.66 s | 166 MB |

More threads make the scan faster (FR-6). With all cores, the scan also uses the most memory, because more directory lists wait in the queue at the same time.

### 3.4 Classifier and duplicate finder (M2)

**Date:** 2026-12-13. The computer, the build, and the threads are the same as in section 3.

These are three runs on the real home folder with `--duplicates`:

| Run | Files | Folders | Scan | Classifier | Items | Duplicate finder |
|----:|------:|--------:|-----:|-----------:|------:|-----------------:|
| 1 | 1,109,569 | 133,916 | 11.44 s | 3.8 ms | 171 | 0.11 s |
| 2 | 1,109,600 | 133,916 | 11.19 s | 3.4 ms | 171 | 0.11 s |
| 3 | 1,109,608 | 133,916 | 11.21 s | 3.5 ms | 171 | 0.11 s |

- **Entries:** 1,243,524.
- **Peak memory:** 242 MB.
- **Duplicates:** 3 groups.

The classifier needs less than 0.1% of the scan time. Most of its rules examine only a small number of known folders.

The duplicate finder was fast because it had few files to read. It reads only files of 1 MB or more, and it does not go into `~/Library`, hidden folders, or the other folders in [architecture.md](architecture.md), section 3.4. Also, the file contents were already in the cache.

To find the memory that each step adds, we measured one process, one step at a time:

| Step | Peak memory |
|------|------------:|
| After the scan | 238 MB |
| After the duplicate finder, 1 thread | 239 MB |
| After the duplicate finder, 8 threads | 240 MB |

The duplicate finder adds approximately 2 MB. The classifier keeps only its items, so it adds almost no memory.

Most of the change since M1 comes from the scan itself. Its peak memory is not the same in each run. On the same day, one scan of the home folder had a peak of 167 MB and a different scan had 238 MB. The cause is the number of directory lists in the queue (section 3.3). All the values are less than the NFR-4 limit.

## 4. Comparison with the requirements

| Requirement | Limit | Home folder | Synthetic tree | Result |
|-------------|------:|------------:|---------------:|:------:|
| NFR-2 (time) | 60 s | 10.85 s | 5.66 s | Pass |
| NFR-4 (memory) | 500 MB | 183 MB | 166 MB | Pass |

The scanner meets NFR-2 and NFR-4. The time is less than 20% of the limit, and the memory is less than 40% of the limit.

With the classifier and the duplicate finder (2026-12-13), the first run took 11.44 s and the peak memory was 242 MB (section 3.4). These values also meet NFR-2 and NFR-4. The memory is less than 50% of the limit.

## 5. Limits of these results

- All runs had the metadata in the cache. We did not measure a cold scan, because `sudo purge` needs an administrator password.
- We did not measure on an Intel Mac or on a hard disk drive. NFR-2 applies only to Apple silicon with an SSD.
- The values include the scanner, the index, the classifier, and the duplicate finder. The GUI (M5) and the AI (M6 and M7) will use more memory. Measure again when these parts are complete.
- We measured the duplicate finder only with the file contents in the cache. A cold run must read each candidate file from the disk, so it is slower. Its time depends on the size of the files that the finder reads.
