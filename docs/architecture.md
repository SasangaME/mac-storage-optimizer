# Mac Storage Optimizer — Architecture

> This document uses ASD-STE100 Simplified Technical English. Sentences are short, use the active voice, and give one idea each.

## 1. Purpose

This document tells how we build the app. It gives the crates, the modules, the data flow, and the safety rules. The requirement IDs (FR-x and NFR-x) refer to [requirements.md](requirements.md). The milestone IDs (M1 to M8) refer to [milestones.md](milestones.md).

![Architecture diagram](images/architecture.svg)

*The architecture of the app. The `app` and `cli` crates use the public API of the `core` crate. The `ai` crate is optional. It connects to one of two LLM backends, and uses only the read-only API of the `core` crate. The cleaner is the only module that changes the disk. The `ai` crate has no access to the cleaner.*

## 2. Cargo Workspace

```
mac-storage-optimizer/
├── core/   # library: scanner, classifier, duplicate finder, cleaner, permissions, settings
├── ai/     # library: LLM backends, AI features, cleanup agent, read-only tools
├── cli/    # command-line front end. We use it to test the core early.
└── app/    # desktop GUI (framework not decided)
```

The crates have these dependencies:

```
app ──► core
app ──► ai ──► core (read-only API only)
cli ──► core
cli ──► ai (optional)
```

These rules apply:

- The `core` crate does not use UI code or AI code (NFR-7).
- The `ai` crate uses only the read-only API of the `core` crate. It cannot call the cleaner (FR-65, NFR-9).
- The `app` and `cli` crates use the `core` crate only through its public API.

## 3. Core Layer (`core`)

The `core` crate has these modules:

| Module | Function | Requirements | Milestone |
|--------|----------|--------------|-----------|
| `scanner` | Walks the disk and measures the space that each file uses. | FR-1 to FR-8 | M1 |
| `index` | Keeps the scan results in memory. Gives queries for the largest items, folder contents, and file details. | FR-2, NFR-4 | M1 |
| `classifier` | Puts each file into a category and gives a reason. | FR-10 to FR-18 | M2 |
| `duplicates` | Finds files that have the same contents. | FR-12 | M2 |
| `cleaner` | Removes files. It is the only module that changes the disk. | FR-30 to FR-36 | M3 |
| `protected` | Keeps the list of protected paths. The cleaner examines each path with this list. | FR-33 | M3 |
| `permissions` | Finds out if the app has Full Disk Access. | FR-40, FR-41 | M4 |
| `settings` | Reads and writes the user settings. | FR-50, FR-51 | M4 |

### 3.1 Scanner

- The scanner runs on a thread pool. It does not run on the UI thread (NFR-3).
- The scanner reads the allocated size of each file (`st_blocks × 512`), not the logical length (FR-3).
- The scanner records the device and inode of each file. It counts a hard-linked file one time only (FR-4).
- The scanner does not follow symbolic links. It does not go into a different volume, unless the user selects that volume (FR-5).
- The scanner sends progress events on a channel. Each event gives the number of files, the total size, and the current path (FR-6).
- The caller can stop the scan with a cancel token (FR-7).
- If the scanner cannot read a path, it records the path and the error. It then continues (FR-8).
- If a file changes or disappears during the scan, the scanner records the path and continues (NFR-8).

### 3.2 Index

The index keeps one compact entry for each file. Each entry has a parent ID, a name, a size, dates, and a category. The index does not keep a full path string for each file. Thus a scan of 1 million files uses less than approximately 500 MB of memory (NFR-4).

The index gives read-only queries. The `ai` crate uses only these queries.

### 3.3 Cleaner

All removals go through the cleaner. The cleaner does these steps for each request:

1. It examines each path with the protected-paths list. It refuses each protected path (FR-33).
2. It examines the confirmation from the caller. The confirmation must agree with the number of files and the total size (FR-32).
3. In Dry Run mode, it returns the result and stops. It does not change the disk (FR-34).
4. It moves each file to the Trash. It removes a file permanently only if the settings permit it and the caller gives the second confirmation (FR-30, FR-31).
5. It writes each removal to the removal log (FR-35).
6. It returns the space that the user got back, and each file that it could not remove, with the reason (FR-36).

The cleaner applies the protected paths itself. It does not trust the UI or the AI to do this (NFR-9).

## 4. AI Layer (`ai`)

The AI layer is optional. It is off by default (FR-68). If the AI layer is not available, scan, review, and removal continue to work (FR-70, NFR-5).

### 4.1 Modules

| Module | Function | Requirements | Milestone |
|--------|----------|--------------|-----------|
| `backend` | Sends requests to the LLM. It has one interface and two backends (section 4.2). | FR-69, FR-70 | M6 |
| `redact` | Hides the user name and other parts of a path before the app sends data. | NFR-5 | M6 |
| `explain` | Explains a file and gives a risk level. | FR-60 | M6 |
| `search` | Changes a plain-language request into filters. | FR-61 | M6 |
| `labels` | Gives a category to items that have no category. | FR-62 | M6 |
| `tools` | Gives the read-only tools for the agent. | FR-64 | M7 |
| `agent` | Runs the cleanup agent and makes the plan. | FR-63, FR-66, FR-67 | M7 |
| `budget` | Counts tokens and stops the agent at the limit. | NFR-10 | M7 |

### 4.2 LLM Backend Configuration

The user selects the LLM backend in the settings. Two backends are available:

| Backend | How it connects | Authentication | Use it when |
|---------|-----------------|----------------|-------------|
| `anthropic-api` | The app sends HTTPS requests to the Claude Messages API. | A Claude API key. The app keeps the key in the macOS keychain (FR-69). | The user has an API key and pays for each token. |
| `claude-code` | The app starts the Claude Code CLI (`claude`) in non-interactive mode. | The login of the user in Claude Code. The app does not keep a key. | The user has Claude Code and uses the Claude plan of the user. |

Both backends use the same `LlmBackend` trait. The features in section 4.1 do not know which backend they use.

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

**The `anthropic-api` backend:**

- Rust has no official Anthropic SDK. The backend sends raw HTTP requests to the Messages API (`POST /v1/messages`).
- The app runs the agent loop itself. It gives the read-only tools as tool definitions. It runs each tool call in the `ai` crate.
- The default model is `claude-opus-5-5`. The user can change the model in the settings.
- The backend reads the token usage from each reply (NFR-10).

**The `claude-code` backend:**

- The app starts `claude -p` with JSON stream output. It reads the events from the output.
- The app turns off all built-in tools of Claude Code, for example Bash, Write, and Edit. Thus the agent cannot run commands or change files (FR-65).
- The app gives the read-only tools through a local MCP server. The server listens only on `127.0.0.1`. It uses a one-time token and stops at the end of the run.
- The app tells Claude Code to use only this MCP server. Claude Code does not load other MCP servers from the configuration of the user.
- The app reads the token usage from the stream events. It stops the process when the run reaches the token limit (NFR-10).
- To stop the agent, the app stops the process (FR-66).
- Before the first run, the app finds out if `claude` is installed and if the user is logged in. If not, the app shows a clear message (FR-70).

**The same rules apply to the two backends:**

- The AI has only read-only tools (FR-64, FR-65).
- The app sends only file data. It never sends the contents of a file (NFR-5).
- The `redact` module hides parts of a path before the app sends data (NFR-5).
- The AI does not examine excluded folders. The tools refuse these folders (FR-67).
- The app treats file names as data that it cannot trust (NFR-9).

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

The plan only selects items. The user removes the items with the usual removal steps (FR-65).

## 5. UI Layer (`app`)

### 5.1 UI Overview

![Main window mockup](images/ui-mockup.svg)

The window has these parts:

- **Sidebar:** disk usage, cleanup categories with the space that the user can get back, the AI assistant, removal history, and Full Disk Access status. A card shows that AI is on, the backend, and which data the app sends (FR-68, NFR-5).
- **Header:** current category, scan summary, size limit, plain-language search (FR-61), and rescan.
- **Space by folder:** a treemap that shows where the disk space goes (FR-21).
- **Cleanup Agent card:** the goal, each step of the agent, and the plan (FR-63, FR-66).
- **File list:** a list that the user can sort and select. It shows the path, category, date of last change, size, and risk level (FR-20, FR-23).
- **Floating action bar:** total size of the selection, Dry Run, and Move to Trash (FR-32, FR-34).

### 5.2 Visual Style

The window uses a translucent "glass" style. If we use Tauri, the `window-vibrancy` crate gives the native window background. Frosted cards, capsule controls, and the floating action bar use CSS (`backdrop-filter`, semi-transparent fills, and light borders).

### 5.3 Threads

- The scanner and the agent run on background threads. The UI thread only shows events (NFR-3).
- The UI gets progress events on a channel. It updates the screen at a fixed rate, not for each event.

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
- The tests examine APFS clones, sparse files, hard links, symbolic links, and paths that the app cannot read (M1).
- The tests make sure that the cleaner never removes a protected path, and that Dry Run does not change the disk (M3).
- The tests make sure that the `ai` crate has no access to the cleaner (M7).
- The tests use a mock `LlmBackend`. Thus the tests do not need a network or an API key.
- A test gives a file name with dangerous instructions to the agent. The test makes sure that no file is removed (NFR-9).

## 8. Open Questions

- Which GUI framework do we use: Tauri, egui, or iced?
- If we sell the app in the Mac App Store, the sandbox can stop the app from starting the `claude` CLI. Then the `claude-code` backend is possibly not available in that version.
- Which backend is the default when the user turns on AI?

## 9. Related Documents

- [Requirements](requirements.md)
- [Milestones](milestones.md)
- [Architecture diagram](images/architecture.svg)
- [UI mockup](images/ui-mockup.svg)
