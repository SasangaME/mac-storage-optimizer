# Mac Storage Optimizer — Milestones

## 1. How to use this document

The requirement IDs (FR-x and NFR-x) refer to [requirements.md](requirements.md). The crate names (`core`, `cli`, and `app`) refer to [architecture.md](architecture.md).

We do the milestones in sequence. At the end of each milestone, the code works and has tests. We use the `cli` crate to test each core function before we make the GUI.

Each task and each test has a box. When you complete a task, change `- [ ]` to `- [x]`.

## 2. Progress

Put an X in the box when a milestone is complete. A milestone is complete when all of its tasks and tests are complete.

- [x] M1 — Core scanner and CLI (complete on 2026-12-02)
- [ ] M2 — Classification (next)
- [ ] M3 — Safe removal
- [ ] M4 — Permissions and settings
- [ ] M5 — GUI
- [ ] M6 — AI assistant
- [ ] M7 — Cleanup agent
- [ ] M8 — Polish and release

## 3. Milestones

### M1 — Core scanner and CLI

In this milestone, we make the scanner. The scanner finds the largest files and folders in a path.

**Requirements:** FR-1 to FR-8, NFR-7, and NFR-8.

**Tasks:**

- [x] Make a scanner in the `core` crate. The scanner sends progress events while it runs.
- [x] Measure the space that each file really uses on the disk.
- [x] Count each hard-linked file one time only.
- [x] Do not follow symbolic links. Stay on one volume, unless the user selects more volumes.
- [x] Let the user stop a scan.
- [x] Record each path that the scanner cannot read. Show these paths at the end of the scan.
- [x] Make a `cli` command that shows the largest files and folders.

**The milestone is complete when:**

- [x] Integration tests on temporary folders pass. The tests examine APFS clones, sparse files, hard links, symbolic links, and paths that the app cannot read.
- [x] We scan a home folder with approximately 1 million files. We record the time and the memory. We compare the results with NFR-2 (60 seconds) and NFR-4 (500 MB). Refer to [benchmarks.md](benchmarks.md).

**Results:**

- The `core` crate has the scanner (`core::scanner`) and the index (`core::index`).
- The `cli` crate has the command `mso scan`. It shows the largest files and folders, the progress, and the paths that it cannot read. Ctrl-C stops the scan.
- The tests are in `core/tests/` and `cli/tests/`. All tests pass.
- A scan of a home folder with 1,086,246 files takes 10.85 seconds and uses 183 MB of memory. Thus the scanner meets NFR-2 and NFR-4.

**Known limits:**

- A clone that the user changed after the copy can make the total too large. The total is never too small. In the home folder test, this added no space. Refer to [architecture.md](architecture.md), section 3.1.
- No integration test examines a second volume. The test must mount a disk image. The code that stays on one volume has no automatic test.
- We measured only with the metadata in the cache. We did not measure a cold scan.

### M2 — Classification

In this milestone, the app puts files into categories. It also finds duplicate files.

**Requirements:** FR-10 to FR-18.

**Tasks:**

- [ ] Make a rule for each category: large files, old files, caches, developer files, downloads and installers, device backups, logs, and Trash.
- [ ] Let the user change the size limit and the age limit. The default size limit is 500 MB. The default age limit is 1 year.
- [ ] Make the duplicate finder. It compares the size first, then part of the contents, then all of the contents.
- [ ] Give a short reason for each file.
- [ ] In the `cli` crate, show the path, size, date of last change, category, and reason for each file.

**Decision before this milestone:** For old files, do we use the date of last access or the date of last change? **Decided on 2026-12-02:** we use the two dates. A file is old only if the two dates are older than the age limit. Refer to section 7 of the requirements.

### M3 — Safe removal

In this milestone, the app removes the files that the user selects. All removals go through one cleaner module.

**Requirements:** FR-30 to FR-36, FR-18 (empty the Trash), and NFR-1.

**Tasks:**

- [ ] Move files to the Trash by default.
- [ ] Make permanent removal available only if the user turns it on. Ask for a second confirmation.
- [ ] Before each removal, ask the user to confirm. Show the number of files and the total size.
- [ ] Apply the list of protected paths in the `core` crate.
- [ ] Make Dry Run mode. In this mode, the app does not change the disk.
- [ ] Record each removal in a local log.
- [ ] After a removal, show the space that the user got back. Show each file that the app could not remove, and the reason.
- [ ] Let the user empty the Trash.

**The milestone is complete when:**

- [ ] Tests show that the app never removes a protected path, even if the user selects it.
- [ ] Tests show that Dry Run mode does not change the disk.

### M4 — Permissions and settings

In this milestone, the app finds out if it has Full Disk Access. It also keeps the user settings.

**Requirements:** FR-40, FR-41, FR-50, and FR-51.

**Tasks:**

- [ ] Find out if the app has Full Disk Access.
- [ ] If the app does not have access, show the folders that it cannot scan.
- [ ] Tell the user how to give access in System Settings → Privacy & Security → Full Disk Access.
- [ ] Let the user change these settings: size limit, age limit, folders to skip, categories to use, and the default removal method.
- [ ] Keep the settings when the app closes.

### M5 — GUI

In this milestone, we make the desktop app. The user reviews the results, selects files, and removes them.

**Requirements:** FR-20 to FR-23 and NFR-3. This milestone also gives the UI for M3 and M4.

**Tasks:**

- [ ] Make a file list. The user can sort the list and filter it.
- [ ] Make a map (treemap) of the space that each folder uses.
- [ ] Let the user show a file in Finder. Let the user see a preview of the file (Quick Look).
- [ ] Let the user select one file, or all files in a category. Show the total size of the selection.
- [ ] Show the confirmation, Dry Run results, and removal results from M3.
- [ ] Show the Full Disk Access status and the settings from M4.
- [ ] Use the glass style and the floating action bar from the [UI mockup](images/ui-mockup.svg).
- [ ] Run the scan on a different thread from the UI. The UI must continue to respond.

**Decision before this milestone:** Which GUI framework do we use: Tauri, egui, or iced?

### M6 — AI assistant

In this milestone, we add the AI features. The AI explains files and finds files. It cannot remove files.

**Requirements:** FR-60, FR-61, FR-62, FR-68, FR-69, FR-70, NFR-5, and NFR-9.

**Tasks:**

- [ ] Keep the AI features off by default. When the user turns them on, show which data the app sends.
- [ ] Keep the API key in the macOS keychain.
- [ ] Let the user ask what a file is. The AI gives one of three risk levels: *safe*, *review*, or *keep*.
- [ ] Change a plain-language request into the usual filters. The user can then change these filters.
- [ ] Let the AI give a category to items that have no category. The rules of the app always have priority over the AI.
- [ ] Let the user hide the user name and other parts of a path.
- [ ] Send only file data, such as path, size, and date. Never send the contents of a file.
- [ ] If the network or the AI service is not available, show a clear message. Scan, review, and removal must continue to work.

**Decision before this milestone:** Does each user give an API key, or do we use our own server?

### M7 — Cleanup agent

In this milestone, we add the cleanup agent. The user gives a goal. The agent makes a cleanup plan. The user must approve the plan.

**Requirements:** FR-63 to FR-67, NFR-9, and NFR-10.

**Tasks:**

- [ ] Give the agent only read-only functions from the `core` crate. These functions show the largest items, folder contents, file details, project type, and duplicates.
- [ ] Make the plan. The plan shows the size, risk level, and reason for each item.
- [ ] Use the plan only to select items in the review list. The user removes the items with the steps from M3.
- [ ] Show the item that the agent examines. Let the user stop the agent at any time.
- [ ] Do not examine the folders that the user excludes. Do not send data about these folders.
- [ ] Show the approximate number of tokens for each run. Stop the agent when it reaches the token limit. Let the user change this limit.

**The milestone is complete when:**

- [ ] Tests show that the agent has no tool that removes, moves, or changes files.
- [ ] Tests show that a dangerous file name cannot cause the removal of a file.

### M8 — Polish and release

In this milestone, we prepare the app for release.

**Requirements:** NFR-2, NFR-4, and NFR-6.

**Tasks:**

- [ ] Measure the speed and the memory of the release build again.
- [ ] Measure a cold scan (after `sudo purge`). M1 measured only with the metadata in the cache.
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
