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

All removals go through the cleaner. For each request, the cleaner does these steps:

1. It compares each path with the list of protected paths. It refuses each protected path (FR-33).
2. It examines the confirmation from the caller. The number of files and the total size must agree with the request (FR-32).
3. In Dry Run mode, it returns the result and stops. It does not change the disk (FR-34).
4. It moves each file to the Trash. It removes a file permanently only if the settings permit permanent removal and the caller gives a second confirmation (FR-30, FR-31).
5. It writes each removal to the removal log (FR-35).
6. It returns the space that the user got back, and each file that it did not remove, with the reason (FR-36).

The cleaner applies the protected paths itself. It does not depend on the UI or the AI for this (NFR-9).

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

The app does not collect usage data (NFR-5).

## 7. Tests

- The `core` crate has unit tests and integration tests. The integration tests use temporary folders (NFR-7).
- M1 tests examine APFS clones, sparse files, hard links, symbolic links, and paths that the app cannot read.
- M2 tests examine each category rule and the duplicate finder on temporary folders. The duplicate tests include hard links, APFS clones, files that the app cannot read, and files that change after the scan.
- The `cli` tests run `mso review` with a temporary folder as the home folder, so they do not read the home folder of the user (M2).
- In M3, tests must show that the cleaner never removes a protected path, and that Dry Run does not change the disk.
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
