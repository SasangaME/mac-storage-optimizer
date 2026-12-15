# Mac Storage Optimizer — Milestones

## 1. How to use this document

The FR and NFR numbers refer to [requirements.md](requirements.md). The crate names (`core`, `cli`, and `app`) refer to [architecture.md](architecture.md).

We do the milestones in sequence. At the end of each milestone, the code works and has tests. Before we make the GUI, we use the `cli` crate to test each core function.

Each task and each test has a box. When you complete one, change `- [ ]` to `- [x]`.

## 2. Progress

A milestone is complete when all of its tasks and tests are complete. Then put an X in its box.

- [x] M1 — Core scanner and CLI (complete on 2026-12-02)
- [x] M2 — Classification (complete on 2026-12-13)
- [x] M3 — Safe removal (complete on 2026-12-15)
- [ ] M4 — Permissions and settings (next)
- [ ] M5 — GUI
- [ ] M6 — AI assistant
- [ ] M7 — Cleanup agent
- [ ] M8 — Polish and release

## 3. Milestones

### M1 — Core scanner and CLI

We make the scanner. It finds the largest files and folders in a path.

**Requirements:** FR-1 to FR-8, NFR-7, and NFR-8.

**Tasks:**

- [x] Make a scanner in the `core` crate. It sends progress events while it runs.
- [x] Measure the space that each file uses on the disk, not its logical length.
- [x] Count each hard-linked file one time only.
- [x] Do not follow symbolic links. Stay on one volume if the user does not select more volumes.
- [x] Let the user stop a scan.
- [x] Record each path that the scanner cannot read, and show these paths at the end of the scan.
- [x] Make a `cli` command that shows the largest files and folders.

**The milestone is complete when:**

- [x] Integration tests on temporary folders pass. The tests examine APFS clones, sparse files, hard links, symbolic links, and paths that the app cannot read.
- [x] We scan a home folder with approximately 1 million files and record the time and the memory. We compare the results with NFR-2 (60 seconds) and NFR-4 (500 MB). Refer to [benchmarks.md](benchmarks.md).

**Results:**

- The `core` crate has the scanner (`core::scanner`) and the index (`core::index`).
- The `cli` crate has the command `mso scan`. It shows the largest files and folders, the progress, and the paths that it cannot read. Ctrl-C stops the scan.
- The tests are in `core/tests/` and `cli/tests/`. All tests pass.
- A scan of a home folder with 1,086,246 files took 10.85 seconds and used 183 MB of memory. This meets NFR-2 and NFR-4.

**Known limits:**

- If the user changes a clone after the copy, the total can be too large. It is never too small. In the home folder test, this added no space. Refer to [architecture.md](architecture.md), section 3.1.
- No integration test examines a second volume, because the test must mount a disk image. The code that keeps the scan on one volume has no automatic test.
- We measured only with the metadata in the cache. We did not measure a cold scan.

### M2 — Classification

The app puts files into categories and finds duplicate files.

**Requirements:** FR-10 to FR-18.

**Tasks:**

- [x] Make a rule for each category: large files, old files, caches, developer files, downloads and installers, device backups, logs, and Trash.
- [x] Let the user change the size limit and the age limit. The default size limit is 500 MB, and the default age limit is 1 year.
- [x] Make the duplicate finder. It compares the size first, then part of the contents, then all of the contents.
- [x] Give a short reason for each file.
- [x] In the `cli` crate, show the path, size, date of last change, category, and reason for each file.

**Decision before this milestone:** For old files, do we use the date of last access or the date of last change? **Decided on 2026-12-02:** we use the two dates. A file is old only if the two dates are older than the age limit. Refer to section 7 of the requirements.

**Results:**

- The `core` crate has the classifier (`core::classifier`) and the duplicate finder (`core::duplicates`). Refer to [architecture.md](architecture.md), sections 3.3 and 3.4.
- The `cli` crate has the command `mso review`. It shows a summary of each category, then the size, date of last change, path, and reason of each item. With `--duplicates`, it also finds duplicates. `--large-limit` and `--age` change the limits.
- The tests are in `core/tests/classifier.rs`, `core/tests/duplicates.rs`, and `cli/tests/review.rs`. All tests pass.
- On a home folder with 1.24 million entries, the classifier took 3.5 ms and the duplicate finder took 0.11 s. Refer to [benchmarks.md](benchmarks.md), section 3.4.

**Known limits:**

- The rule for old simulators shows all simulator devices, because the index does not show which iOS versions are in use. The reason tells the user to examine each device before removal.
- The size and age rules also select files in `~/Library`, for example the disk image of a virtual machine. If the user removes such a file, an app can stop working. This is an open question in section 6 of the requirements.
- A path rule finds its folder only if the folder is below the scan root. For example, a scan of only `~/Library/Caches/Google` gives no cache items.
- We measured the duplicate finder only with the file contents in the cache. We did not measure a cold run.

### M3 — Safe removal

The app removes the files that the user selects. All removals go through one module, the cleaner.

**Requirements:** FR-30 to FR-36, FR-18 (empty the Trash), and NFR-1.

**Tasks:**

- [x] Move files to the Trash by default.
- [x] Make permanent removal available only if the user turns it on, and ask for a second confirmation.
- [x] Before each removal, ask the user to confirm. Show the number of files and the total size.
- [x] Apply the list of protected paths in the `core` crate.
- [x] Make a Dry Run mode that does not change the disk.
- [x] Record each removal in a local log.
- [x] After a removal, show the space that the user got back. Show each file that the app could not remove, with the reason.
- [x] Let the user empty the Trash.

**Decisions before this milestone:**

- Does the second confirmation of a permanent removal also apply to "empty the Trash"? **Decided on 2026-12-14:** yes. Each permanent removal needs the second confirmation. "Empty the Trash" does not need the permanent-removal setting.
- For the user folders, for example `~/Documents`, does the app protect only the folder, or also its contents? **Decided on 2026-12-15:** only the folder. The app protects all of the contents only for system data and app data, for example the keychains and the Photos library.

Refer to section 7 of the requirements.

**The milestone is complete when:**

- [x] Tests show that the app never removes a protected path, even if the user selects it.
- [x] Tests show that Dry Run mode does not change the disk.

**Results:**

- The `core` crate has the cleaner (`core::cleaner`) and the protected paths (`core::protected`). Refer to [architecture.md](architecture.md), sections 3.5 and 3.6.
- A removal has two steps. `plan` reads the disk and gives the Dry Run result. `execute` removes the items after the user confirms. `execute` does the protected check again, and it does not remove an item that changed after the plan.
- The cleaner moves items to the Trash with `NSFileManager`. It removes items permanently only with the setting and the second confirmation. It writes each item to the removal log (`removals.jsonl`).
- The `cli` crate has three new commands:
  - `mso remove PATH...` moves files and folders to the Trash.
  - `mso clean --category NAME` scans, then removes all items of the categories.
  - `mso empty-trash` removes the items in the Trash permanently.

  Each command shows the plan, then asks for a confirmation. `--dry-run` shows the plan and changes nothing. `--permanent` removes permanently, with a second confirmation (the user types `delete`). Until M4 has the settings, permanent removal also needs the hidden option `--allow-permanent`.
- The milestone tests are in `core/tests/milestone_m3.rs` (6 tests) and `cli/tests/clean.rs` (`dry_run_through_each_command_does_not_change_the_disk`). They try each protected rule in seven forms, with `plan` and with `execute`. To examine the tests, we changed the protected check two times on purpose: first without the tree rules, then without the case comparison. The milestone tests failed for each change.
- The other tests are in `core/tests/protected.rs`, `cleaner.rs`, `removal_log.rs`, `execute.rs`, `permanent.rs`, `empty_trash.rs`, and `cli/tests/clean.rs`. All tests pass.

**Known limits:**

- A short time stays between the last check of an item and its removal. If a different program changes the item in this time, the cleaner does not find the change.
- The cleaner does not find a change in the contents of a folder after the plan, if the folder itself is the same. The report gives the size from the plan.
- `remove_dir_all` does not examine volumes. If a volume is mounted inside a folder after the plan, the cleaner does not find it.
- A file with a hard link in two items is counted in each item. The total can be too large, but it is never too small.
- If the app stops between a removal and its line in the log, that line is lost.
- The app empties only the Trash of the home folder, not the `.Trashes` folders on other volumes. Without Full Disk Access, the app cannot read `~/.Trash`. M4 must tell the user about this.
- The Finder command "Put Back" does not work for items that the app moved. The removal log keeps the old path and the Trash path, but the app cannot move an item back yet.
- The tests use a temporary folder in place of the real Trash. Only one test uses the real Trash, and it is ignored by default. We ran it one time, and it passed.

### M4 — Permissions and settings

The app finds out if it has Full Disk Access, and it keeps the user settings.

**Requirements:** FR-40, FR-41, FR-50, and FR-51.

**Tasks:**

- [ ] Find out if the app has Full Disk Access.
- [ ] If the app does not have access, show the folders that it cannot scan.
- [ ] Tell the user how to give access in System Settings → Privacy & Security → Full Disk Access.
- [ ] Let the user change these settings: the size limit, the age limit, the folders to skip, the categories to use, and the default removal method.
- [ ] Keep the settings when the app closes.

### M5 — GUI

We make the desktop app. In it, the user examines the results, selects files, and removes them.

**Requirements:** FR-20 to FR-23 and NFR-3. This milestone also gives the UI for M3 and M4.

**Tasks:**

- [ ] Make a file list that the user can sort and filter.
- [ ] Make a map (treemap) of the space that each folder uses.
- [ ] Let the user show a file in Finder, or see a preview of it with Quick Look.
- [ ] Let the user select one file, or all files in a category. Show the total size of the selection.
- [ ] Show the confirmation, the Dry Run results, and the removal results from M3.
- [ ] Show the Full Disk Access status and the settings from M4.
- [ ] Use the glass style and the floating action bar from the [UI mockup](images/ui-mockup.svg).
- [ ] Run the scan on a different thread from the UI, so that the UI continues to respond.

**Decision before this milestone:** Which GUI framework do we use: Tauri, egui, or iced?

### M6 — AI assistant

We add the AI features. The AI tells the user what files are and finds files, but it cannot remove files.

**Requirements:** FR-60, FR-61, FR-62, FR-68, FR-69, FR-70, NFR-5, and NFR-9.

**Tasks:**

- [ ] Keep the AI features off by default. When the user turns them on, show which data the app sends.
- [ ] Keep the API key in the macOS keychain.
- [ ] Let the user ask what a file is. The AI gives one of three risk levels: *safe*, *review*, or *keep*.
- [ ] Change a plain-language request into the usual filters. The user can then change these filters.
- [ ] Let the AI give a category to items that have no category. The rules of the app always have priority over the AI.
- [ ] Let the user hide the user name and other parts of a path.
- [ ] Send only file data, such as the path, size, and date. Never send the contents of a file.
- [ ] If the network or the AI service is not available, show a clear message. Scan, review, and removal must continue to work.

**Decision before this milestone:** Does each user give an API key, or do we use our own server?

### M7 — Cleanup agent

We add the cleanup agent. The user gives a goal, the agent makes a cleanup plan, and the user must approve the plan.

**Requirements:** FR-63 to FR-67, NFR-9, and NFR-10.

**Tasks:**

- [ ] Give the agent only read-only functions from the `core` crate. These functions show the largest items, folder contents, file details, project type, and duplicates.
- [ ] Make the plan. It shows the size, risk level, and reason for each item.
- [ ] Use the plan only to select items in the review list. The user removes the items with the steps from M3.
- [ ] Show the item that the agent examines. Let the user stop the agent at any time.
- [ ] Do not examine the folders that the user excludes, and do not send data about them.
- [ ] Show the approximate number of tokens for each run. Stop the agent when it gets to the token limit. Let the user change this limit.

**The milestone is complete when:**

- [ ] Tests show that the agent has no tool that removes, moves, or changes files.
- [ ] Tests show that a dangerous file name cannot cause the removal of a file.

### M8 — Polish and release

We prepare the app for release.

**Requirements:** NFR-2, NFR-4, and NFR-6.

**Tasks:**

- [ ] Measure the speed and the memory of the release build again.
- [ ] Measure a cold scan, after `sudo purge`. M1 and M2 measured only with the data in the cache.
- [ ] Make sure that the app runs on macOS 13 or later, on Apple silicon and Intel Macs.
- [ ] Add the app icon and the first-start steps.
- [ ] Package, sign, and notarize the app.

**Decision before this milestone:** Do we sell the app in the Mac App Store, or do we give a notarized download? The App Store sandbox limits access to the disk.

## 4. Requirement Coverage

This table shows the milestone for each requirement.

| Requirements | Milestone |
|--------------|-----------|
| FR-1 to FR-8 | M1 |
| FR-10 to FR-18 | M2. The removal part of FR-18 is in M3. |
| FR-20 to FR-23 | M5 |
| FR-30 to FR-36 | M3 |
| FR-40, FR-41, FR-50, FR-51 | M4. The UI is in M5. |
| FR-60 to FR-62, FR-68 to FR-70 | M6 |
| FR-63 to FR-67 | M7 |
| NFR-1 | M3 |
| NFR-2, NFR-4 | M1 (first measurement) and M8 (last measurement) |
| NFR-3 | M5 |
| NFR-5 | M6 |
| NFR-6 | M8 |
| NFR-7, NFR-8 | All milestones, from M1 |
| NFR-9 | M6 and M7 |
| NFR-10 | M7 |

## 5. Related Documents

- [Requirements](requirements.md)
- [Architecture](architecture.md)
- [Benchmarks](benchmarks.md)
- [UI mockup](images/ui-mockup.svg)
