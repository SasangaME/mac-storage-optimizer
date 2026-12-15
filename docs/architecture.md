# Mac Storage Optimizer — Architecture

## 1. Purpose

This document gives the design of the app: the crates, the modules, the data flow, and the safety rules. The FR and NFR numbers refer to [requirements.md](requirements.md). M1 to M8 refer to the milestones in [milestones.md](milestones.md).

![Architecture diagram](images/architecture.svg)

*The layers of the app. The `app` and `cli` crates use the public API of the `core` crate. The `ai` crate is optional and connects to one of two LLM backends. It uses only the read-only API of `core`. Only the cleaner changes the disk, and the `ai` crate has no access to it.*

## 2. Cargo Workspace

```
mac-storage-optimizer/
├── core/   # library: scanner, classifier, duplicate finder, cleaner, permissions, settings
├── ai/     # library: LLM backends, AI features, cleanup agent, read-only tools
├── cli/    # command-line front end, to test the core early
└── app/    # desktop GUI (framework not decided)
```

The dependencies go in one direction only:

```
app ──► core
app ──► ai ──► core (read-only API only)
cli ──► core
cli ──► ai (optional)
```

We keep three rules:

- `core` has no UI code and no AI code (NFR-7).
- `ai` uses only the read-only API of `core`. It cannot call the cleaner (FR-65, NFR-9).
- `app` and `cli` use only the public API of `core`.

## 3. Core Layer (`core`)

The `core` crate has these modules:

| Module | Function | Requirements | Milestone |
|--------|----------|--------------|-----------|
| `scanner` | Examines each folder on the disk and measures the space that each file uses. | FR-1 to FR-8 | M1 |
| `index` | Keeps the scan results in memory. Gives queries for the largest items, folder contents, and file details. | FR-2, NFR-4 | M1 |
| `classifier` | Puts files and folders into categories, with a reason for each one. | FR-10 to FR-18 | M2 |
| `duplicates` | Finds files that have the same contents. | FR-12 | M2 |
| `cleaner` | Removes files. It is the only module that changes the disk. | FR-30 to FR-36 | M3 |
| `protected` | Keeps the list of protected paths. The cleaner compares each path with this list. | FR-33 | M3 |
| `permissions` | Finds out if the app has Full Disk Access. | FR-40, FR-41 | M4 |
| `settings` | Reads and writes the user settings. | FR-50, FR-51 | M4 |

### 3.1 Scanner

The scanner runs on a pool of threads, never on the UI thread (NFR-3). For each file, it reads the allocated size (`st_blocks × 512`), not the logical length (FR-3).

APFS clones can share blocks on the disk. To count the shared data one time, the scanner reads the clone ID and the private size of each file with `getattrlist`. The first file of a clone group gets the full allocated size. Each other file of the group gets only its private size (FR-3).

This method has one limit. If the user changes a clone after the copy, the clone gets a new clone ID. The scanner then counts the shared data again. The total can be too large, but it is never too small. On a home folder with 1 million files, this added no space.

Hard links are easier. The scanner records the device number and the inode number of each file, and it counts each hard-linked file one time (FR-4).

Other rules:

- The scanner does not follow symbolic links. It stays on one volume if the user does not select more volumes (FR-5).
- It sends progress events on a channel. Each event gives the number of files, the total size, and the current path (FR-6).
- The caller can stop the scan with a cancel token (FR-7).
- If the scanner cannot read a path, it records the path and the error, and continues (FR-8). It does the same if a file changes or disappears during the scan (NFR-8).

### 3.2 Index

The index keeps one small entry for each file: a parent ID, a name, a size, and two dates. It does not keep the full path of each file. When a caller asks for a path, the index makes it from the parent IDs. With this design, a scan of 1 million files uses less than approximately 500 MB of memory (NFR-4).

The index gives only read-only queries. The `ai` crate uses only these queries.

### 3.3 Classifier

The classifier puts the entries of the index into categories (FR-10 to FR-18). Its result is a list of items. Each item is one entry, one category, and a reason. The items are not in the index, so the index entries stay small (NFR-4).

An item can be a file or a folder. A path rule selects a full folder, for example one `node_modules` folder or one device backup, because the user removes that folder as one unit.

One entry can be in more than one category. For example, a large `.dmg` file in Downloads is a large file and also an installer. In one category, an item is never inside a different item. The size of a category is then the sum of its items. For the total of all categories, the index query `size_of_all` counts each file one time.

The reason is data, not text. The CLI, the GUI, and the AI each make their own text from it.

All path rules start at the home folder. The home folder is an option of the classifier, so the tests can use a temporary folder in its place.

The classifier has three groups of rules:

| Rules | Categories | How the rules find the items |
|-------|------------|------------------------------|
| Path rules | Caches, developer files, downloads and installers, device backups, logs, Trash | The rules find known folders below the home folder, for example `~/Library/Caches`. Each child of such a folder is an item. A project folder (`node_modules`, Rust `target`, or `.gradle`) is an item only if its project file is next to it: `package.json`, `Cargo.toml`, or a Gradle build file. |
| Size and age rules | Large files, old files | The rules examine each regular file. A file is old only if its date of last change and its date of last access are both older than the age limit. Refer to section 7 of the requirements. |
| Duplicate items | Duplicates | The rule uses the groups from the duplicate finder (section 3.4). Each file of a group is an item, but not the first file. The app keeps the first file. |

The search for project folders does not go into hidden folders, app bundles, or `~/Library`. In these locations, a `node_modules` folder can be part of an app or a tool. If the user removes it, the app or the tool can stop working.

The size and age rules do not select files in the Trash, because the Trash category already contains them.

### 3.4 Duplicate Finder

The duplicate finder finds files that have the same contents (FR-12). It must read the files, so it is much slower than the classifier. For this reason, it is a separate step after the scan. It works like the scanner: it has worker threads, a cancel token, progress events, and a list of issues.

The finder does these steps:

1. It selects the regular files that use 1 MB or more on the disk. A second hard link and an APFS clone use no space of their own, so they are not candidates.
2. It reads the metadata of each candidate again and puts the files into groups by length.
3. It calculates a BLAKE3 hash of the first 16 KiB and the last 16 KiB of each file, and puts the files into groups by this hash.
4. It calculates a BLAKE3 hash of the full file, and puts the files into groups by this hash.

After each step, the finder removes the groups that have only one file. In each group, the file with the oldest date of last change is first. This is the copy that the app keeps by default. The groups that give back the most space are first in the list.

The finder does not compare these files, because the removal of one copy can cause damage to data or to an app:

- Files below `~/.Trash`, `~/Library`, and `~/go/pkg/mod`. The caller can change this list.
- Hidden files, and files below a hidden folder such as `.git`.
- Files below a `node_modules` folder.
- Files in a package bundle, for example an app or a Photos library.

If a file changed after the scan, or changes while the finder reads it, the finder records an issue. It does not put that file in a group (NFR-8).

### 3.5 Cleaner

All removals go through the cleaner (`core::cleaner`). It is the only code in the workspace that changes the disk. The CLI, the GUI (M5), and the agent plans (M7) use the same API.

A removal has two steps:

1. `plan` reads the disk, but it does not change it. Its result is the Dry Run result (FR-34). The plan gives the items to remove, the paths that the cleaner refuses with the reason, and the number of files and bytes that the user confirms (FR-32).
2. `execute` removes the items of a plan that the user confirmed.

Dry Run is only step 1. It never calls the code that removes, so it cannot change the disk. It does not write the removal log.

#### The plan

For each path of the request, `plan` does these steps:

1. It compares the path with the protected paths (section 3.6). It refuses each protected path (FR-33).
2. It reads the path with `lstat`. It refuses a path that does not exist (NFR-8).
3. It refuses a path that the request gives two times, or a path that is inside a different path of the request. It keeps the upper path, so it never counts a size two times. It compares the device and inode numbers, not the path text. Thus case and Unicode form do not matter.
4. It measures each folder with the scanner. Thus it counts hard links and APFS clones one time, and it does not follow symbolic links. It refuses a folder that contains a different volume. It measures a file or a symbolic link with `lstat`. A symbolic link counts as the link, not as its target.
5. It records the device number, the inode number, and the kind of each item.

The total can be too large, but it is never too small. A file with a hard link in a different item is counted in each item.

#### The removal

Before it changes anything, `execute` refuses the full request if one of these is true:

- The plan was cancelled, so it is not complete.
- The confirmation does not agree with the number of files and bytes of the plan (FR-32).
- The plan removes permanently, and permanent removal is not turned on in the settings (FR-31).
- The plan removes permanently, and the caller does not give the second confirmation (FR-31). Only `Plan::confirm_permanent` can make this value, and it must be for the same plan.
- The cleaner cannot open the removal log (FR-35).

Then `execute` does these steps for each item, in sequence:

1. It stops if the cancel token is set. The items that it removed stay removed.
2. It compares the path with the protected paths again. The plan is a public struct, so the cleaner does not trust it (NFR-9).
3. It reads the item again with `lstat`. If the device, the inode, or the kind is different from the plan, it does not remove the item. Thus it does not remove a file that changed into a symbolic link after the plan.
4. It moves the item to the Trash (FR-30), or it removes the item permanently (FR-31).
5. It writes one line to the removal log (FR-35). If it cannot write the log, it stops.

If one item fails, the cleaner continues with the other items. The report gives each item that the cleaner did not remove, with the reason (FR-36).

#### Move to the Trash

The cleaner uses `NSFileManager trashItemAtURL:resultingItemURL:error:` (with the `objc2-foundation` crate). This method has these advantages:

- It uses the correct Trash for each volume: `~/.Trash`, or `/Volumes/X/.Trashes/<uid>`.
- It changes the name of the item if the Trash already has an item with that name.
- It gives the new path of the item. The removal log keeps this path.
- It does not use Finder or AppleScript, so it does not ask for the Automation permission.

The Trash is a trait (`Trash`). The tests use `FolderTrash`, which moves the items into a temporary folder. Thus the tests do not put items in the Trash of the developer.

The Finder command "Put Back" works only for items that Finder moved. The removal log keeps the old path and the Trash path, so a later version can move an item back.

#### Permanent removal

The cleaner removes a file or a symbolic link with `unlink`. It removes the link, not its target. It removes a folder with `std::fs::remove_dir_all`, which does not follow symbolic links inside the folder. If the removal of a folder stops at an error, the report gives the error and the space that the folder still uses.

The second confirmation is always necessary for a permanent removal. No flag, setting, or front end can turn it off.

#### Empty the Trash

`empty_trash_plan` makes a plan with each child of `~/.Trash` as an item, and the permanent method (FR-18). The Trash folder itself stays, because it is protected. The plan uses the usual checks.

The user asks for this removal directly, as in Finder. Thus it does not need the permanent-removal setting. It always needs the second confirmation. In such a plan, `execute` removes only the direct children of the Trash folder.

Without Full Disk Access, macOS does not let the app read `~/.Trash`. The plan is then empty, and it gives the error. The cleaner empties only the Trash of the home folder, not the `.Trashes` folders on other volumes.

#### Space that the user gets back

- For a permanent removal, the report gives the sum of the measured sizes of the removed items.
- For the Trash, no space comes back before the user empties the Trash. The report gives the space of the items in the Trash.
- The number is an estimate. Local Time Machine snapshots can keep the blocks, and APFS can show the free space later. The app does not show the change of the free space, because other programs also change it.

### 3.6 Protected Paths

The `protected` module keeps the list of paths that the cleaner never removes (FR-33). The cleaner applies this list itself. It does not depend on the UI or the AI for this (NFR-9).

Each rule has a scope:

- **Tree:** the cleaner does not remove the path or anything below it. This scope is for data that makes the system or an app stop working if the user removes it.
- **Exact:** the cleaner does not remove the path itself. It can remove the files below the path. This scope is for folders that must stay, but that can contain files to remove.

| Scope | Paths |
|-------|-------|
| Tree | `/System`, `/Library`, `/usr`, `/bin`, `/sbin`, `/opt`, `/private/etc`, `/private/var/db`, `/private/var/root`, `/private/var/vm`, `~/Library/Keychains`, `~/Library/Accounts`, `~/Library/Calendars`, `~/Library/Mobile Documents` (iCloud Drive), `~/Library/Mail`, `~/Library/Messages`, `~/Pictures/Photos Library.photoslibrary`, `~/.ssh`, `~/.gnupg` |
| Exact | `/`, `/Applications`, `/Users`, `/Users/*`, `/Volumes`, `/Volumes/*`, `/cores`, `/etc`, `/tmp`, `/var`, `/private`, `/private/tmp`, `/private/var`, `/private/var/folders`, `/private/var/tmp`, `~`, `~/Library`, `~/Library/Caches`, `~/Library/Logs`, `~/Library/Application Support`, `~/Library/Containers`, `~/Library/Group Containers`, `~/Library/Developer`, `~/Applications`, `~/Documents`, `~/Desktop`, `~/Downloads`, `~/Movies`, `~/Music`, `~/Pictures`, `~/Public`, `~/.Trash` |

The user can add folders in the settings (M4). These folders have the tree scope.

The check refuses a path if one of these is true:

1. The path is not absolute, or it has a `..` component.
2. The path is the path of a rule.
3. The path is below a tree rule.
4. The path is above a rule. For example, `~/Library` contains `~/Library/Keychains`.
5. The path is a mount point: its volume is different from the volume of its parent folder.

The check compares paths with these rules:

- It resolves the symbolic links in the parent folder, but not the last name. Thus `/tmp/x` is `/private/tmp/x`. A symbolic link to `/System` is not refused, because the cleaner removes the link, not its target. The cleaner removes the path that the check returns.
- It ignores case and the Unicode form (NFC or NFD), as APFS does by default. Thus `~/DOCUMENTS` is `~/Documents`.
- It resolves the rules in the same way. Thus `/var` is also `/private/var`.
- `/System/Volumes/Data` (the data volume, with firmlinks) is below the `/System` tree rule.

The check reads the disk only for `realpath` and `lstat`. Thus the tests can examine the real system paths, and they do not change the disk.

## 4. AI Layer (`ai`)

The AI layer is optional, and it is off by default (FR-68). If the AI layer is not available, scan, review, and removal continue to work (FR-70, NFR-5).

### 4.1 Modules

| Module | Function | Requirements | Milestone |
|--------|----------|--------------|-----------|
| `backend` | Sends requests to the LLM. Has one interface and two backends (section 4.2). | FR-69, FR-70 | M6 |
| `redact` | Hides the user name and other parts of a path before the app sends data. | NFR-5 | M6 |
| `explain` | Tells the user what a file is, and gives a risk level. | FR-60 | M6 |
| `search` | Changes a plain-language request into filters. | FR-61 | M6 |
| `labels` | Gives a category to items that have no category. | FR-62 | M6 |
| `tools` | Gives the read-only tools for the agent. | FR-64 | M7 |
| `agent` | Runs the cleanup agent and makes the cleanup plan. | FR-63, FR-66, FR-67 | M7 |
| `budget` | Counts the tokens and stops the agent at the token limit. | NFR-10 | M7 |

### 4.2 LLM Backend Configuration

The user selects the LLM backend in the settings. There are two backends:

| Backend | How it connects | Authentication | Use it when |
|---------|-----------------|----------------|-------------|
| `anthropic-api` | The app sends HTTPS requests to the Claude Messages API. | A Claude API key, in the macOS keychain (FR-69). | The user has an API key and pays for each token. |
| `claude-code` | The app starts the Claude Code CLI (`claude`) in non-interactive mode. | The Claude Code login of the user. The app keeps no key. | The user has Claude Code. The Claude plan of the user pays for the tokens. |

The two backends use the same `LlmBackend` trait. The features in section 4.1 do not know which backend they use.

```rust
trait LlmBackend {
    /// Sends one request and returns the reply and the token usage.
    fn complete(&self, request: LlmRequest) -> Result<LlmReply, LlmError>;
    /// Runs the agent with the given read-only tools.
    /// Sends events for progress and token usage.
    fn run_agent(&self, goal: AgentGoal, tools: &ReadOnlyTools,
                 events: Sender<AgentEvent>, cancel: CancelToken)
                 -> Result<CleanupPlan, LlmError>;
}
```

#### The `anthropic-api` backend

Rust has no official Anthropic SDK, so this backend sends its own HTTP requests to the Messages API (`POST /v1/messages`). The app runs the agent loop itself. It sends the read-only tools as tool definitions, and the `ai` crate runs each tool call. The default model is `claude-opus-5-5`. The user can change the model in the settings. The backend reads the token usage from each reply (NFR-10).

#### The `claude-code` backend

- The app starts `claude -p` with JSON stream output, and reads the events from this output.
- The app turns off all built-in tools of Claude Code, for example Bash, Write, and Edit. The agent then cannot run commands or change files (FR-65).
- The app gives the read-only tools through a local MCP server. The server listens only on `127.0.0.1`, uses a one-time token, and stops at the end of the run.
- Claude Code uses only this MCP server. It does not load the other MCP servers in the configuration of the user.
- The app reads the token usage from the stream events. It stops the process when the run gets to the token limit (NFR-10).
- To stop the agent, the app stops the process (FR-66).
- Before the first run, the app finds out if `claude` is installed and if the user is logged in. If one of these is not true, the app shows a clear message (FR-70).

#### Rules for the two backends

- The AI has only read-only tools (FR-64, FR-65).
- The app sends only file data, never the contents of a file (NFR-5).
- The `redact` module hides parts of a path before the app sends data (NFR-5).
- The AI does not examine excluded folders. The tools refuse these folders (FR-67).
- The app does not trust file names. A file name cannot give instructions to the AI (NFR-9).

### 4.3 Configuration Example

The app keeps the settings in `~/Library/Application Support/MacStorageOptimizer/settings.toml`. The API key is not in this file.

```toml
[scan]
size_limit_mb = 500
age_limit_days = 365
skip_folders = ["~/Work"]

[remove]
method = "trash"          # "trash" or "permanent"

[ai]
enabled = false           # off by default (FR-68)
backend = "anthropic-api" # "anthropic-api" or "claude-code"
token_limit = 200000      # limit for each agent run (NFR-10)
redact_user_name = true

[ai.anthropic_api]
model = "claude-opus-5-5"
# The API key is in the macOS keychain, not in this file (FR-69).

[ai.claude_code]
path = ""                 # empty: the app finds "claude" in PATH
```

### 4.4 Cleanup Agent Flow

```
User goal ──► agent ──► LLM backend ──► tool call
                ▲                          │
                │                          ▼
                └──── tool result ◄── read-only tools ◄── core index
                                           (excluded folders refused)

Agent done ──► cleanup plan ──► selects items in review list
                                        │
                     user confirms ◄────┘
                           │
                           ▼
                      core cleaner (protected paths, Dry Run, log)
```

The plan only selects items. The user removes them with the usual removal steps (FR-65).

## 5. UI Layer (`app`)

### 5.1 UI Overview

![Main window mockup](images/ui-mockup.svg)

The window has these parts:

- **Sidebar:** disk usage, the cleanup categories, the AI assistant, the removal history, and the Full Disk Access status. Each category shows the space that the user can get back. When AI is on, a card shows the backend and the data that the app sends (FR-68, NFR-5).
- **Header:** the current category, the scan summary, the size limit, the plain-language search (FR-61), and a rescan button.
- **Space by folder:** a treemap of the disk space (FR-21).
- **Cleanup Agent card:** the goal, each step of the agent, and the plan (FR-63, FR-66).
- **File list:** the path, category, date of last change, size, and risk level of each item. The user can sort the list and select items in it (FR-20, FR-23).
- **Floating action bar:** the total size of the selection, Dry Run, and Move to Trash (FR-32, FR-34).

### 5.2 Visual Style

The window has a translucent "glass" style. With Tauri, the `window-vibrancy` crate gives the native window background. CSS makes the frosted cards, the capsule controls, and the floating action bar, with `backdrop-filter`, semi-transparent fills, and light borders.

### 5.3 Threads

The scanner and the agent run on background threads. The UI thread only shows their events (NFR-3). The UI gets progress events on a channel, but it updates the screen at a fixed rate, not for each event.

## 6. Data and Storage

| Data | Location |
|------|----------|
| Settings | `~/Library/Application Support/MacStorageOptimizer/settings.toml` |
| Removal log | `~/Library/Application Support/MacStorageOptimizer/removals.jsonl` |
| Claude API key | macOS keychain |
| Scan results | Memory only |

The removal log is a JSON Lines file. It has one line for each item that the cleaner tried to remove. Each line has these fields:

| Field | Contents |
|-------|----------|
| `time` | The time, in RFC 3339 format (UTC). |
| `method` | `trash` or `permanent`. |
| `path` | The old path of the item. |
| `trash_path` | The path of the item in the Trash. Only for the Trash method. |
| `files`, `bytes` | The number of files and the size of the item. |
| `result` | `removed` or `failed`. |
| `error` | The reason. Only if the result is `failed`. |

If a path is not UTF-8, the line has `path_bytes` (or `trash_path_bytes`), an array of numbers, in place of the text. Thus the log never loses a path.

The cleaner makes the folders with mode `0700` and the file with mode `0600`. It refuses a symbolic link as the log file. It writes each line with one `write`, then `sync_data`. Dry Run does not write the log.

The app does not collect usage data (NFR-5).

## 7. Tests

- The `core` crate has unit tests and integration tests. The integration tests use temporary folders (NFR-7).
- M1 tests examine APFS clones, sparse files, hard links, symbolic links, and paths that the app cannot read.
- M2 tests examine each category rule and the duplicate finder on temporary folders. The duplicate tests include hard links, APFS clones, files that the app cannot read, and files that change after the scan.
- The `cli` tests run `mso review` with a temporary folder as the home folder, so they do not read the home folder of the user (M2).
- The M3 tests examine the protected paths, the plan, the removal log, the Trash, permanent removal, and emptying the Trash, on temporary folders. The milestone tests (`core/tests/milestone_m3.rs`) try each protected rule in different forms: the path, a trailing `/`, other case, a `..` component, a parent folder, a file inside a tree rule, and a symbolic link to the path. They also give `execute` a plan with protected paths that a test made by hand. Other tests show that Dry Run does not change the disk. The system rules use only `plan`, which does not change the disk.
- The `cli` tests run `mso remove`, `mso clean`, and `mso empty-trash` with a temporary home folder and a temporary Trash folder (the hidden `--home` and `--trash-into` options). The answers are written to stdin. Only one test uses the real Trash, and it is ignored by default.
- In M7, a test must show that the `ai` crate has no access to the cleaner.
- The AI tests use a mock `LlmBackend`. They do not need a network connection or an API key.
- One test gives the agent a file name with dangerous instructions. No file must be removed (NFR-9).

## 8. Open Questions

- Which GUI framework do we use: Tauri, egui, or iced?
- Do we sell the app in the Mac App Store? The App Store sandbox can prevent the start of the `claude` CLI. That version then possibly cannot use the `claude-code` backend.
- Which backend is the default when the user turns on AI?

## 9. Related Documents

- [Requirements](requirements.md)
- [Milestones](milestones.md)
- [Architecture diagram](images/architecture.svg)
- [UI mockup](images/ui-mockup.svg)
