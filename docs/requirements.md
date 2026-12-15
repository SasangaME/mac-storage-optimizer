# Mac Storage Optimizer — Requirements

## 1. Purpose

Mac Storage Optimizer is a desktop app for macOS, written in Rust. It finds large files and files that the user does not need. It then helps the user remove them without risk.

The app has three layers:

- **Core layer.** A Rust library. It scans the disk and measures the space that each file uses. It puts files into categories and removes the files that the user selects.
- **UI layer.** It shows the scan results. The user examines the results and selects the files to remove.
- **AI layer.** This layer is optional. It uses a large language model (Claude) to tell the user what files are and to make cleanup plans. The AI can select files for removal, but it cannot remove them.

### UI mockup

![Main window mockup](images/ui-mockup.svg)

*The main window, with sample data. The sidebar shows disk usage, the cleanup categories, and the AI assistant. At the bottom of the sidebar, a card tells the user that AI is on and which data it sends (NFR-5). The user can type a plain-language search at the top (FR-61).*

*The main area shows a map of the space by folder. The Cleanup Agent card shows the goal, each step of the agent, and the plan (FR-63, FR-66). The file list shows a risk level for each file. AI explanations are purple. An Explain button shows on the row under the pointer (FR-60). The action bar at the bottom shows the selection, Dry Run, and Move to Trash.*

## 2. Scope

### In scope

- Scan a folder that the user selects, or a full volume. This includes the internal SSD and external drives.
- Find files that are large, duplicate, or easy to make again.
- Let the user examine, select, and remove these files without risk.
- Give an AI assistant that tells the user what files are, finds files from a plain-language request, and makes cleanup plans. The user must approve each plan.

### Out of scope (first version)

- Windows and Linux.
- Cleanup that starts automatically on a schedule.
- Management of cloud storage, for example iCloud Drive or Dropbox. The app shows only the local space that these services use.
- Changes to locations that macOS protects with System Integrity Protection.

## 3. Functional Requirements

### 3.1 Scan

| ID | Requirement |
|----|-------------|
| FR-1 | The user can scan a folder, the home folder, or a full volume. |
| FR-2 | The scan shows the size of each file and the total size of each folder. |
| FR-3 | The app measures the space that a file uses on the disk, not its logical length. APFS clones and sparse files then do not show as too large. |
| FR-4 | The app counts a hard-linked file one time only. |
| FR-5 | The scan does not follow symbolic links. It stays on one volume if the user does not select more volumes. |
| FR-6 | The scan uses many threads at the same time. During the scan, the app shows the number of files, the total size, and the current path. |
| FR-7 | The user can stop a scan before it is complete. |
| FR-8 | If the app cannot read a path, it continues the scan. At the end, it shows a list of these paths. |

### 3.2 Categories

The app puts each file that it finds into a category:

| ID | Category | Examples |
|----|----------|----------|
| FR-10 | Large files | Files larger than a size limit. The user can change the limit. The default limit is 500 MB. |
| FR-11 | Old files | Files that no person opened or changed for a period. The user can change the period. The default period is 1 year. A file is old only if its date of last change and its date of last access are both older than the period. Refer to section 7. |
| FR-12 | Duplicates | Files that have the same contents. The app compares the size first, then part of the contents, then all of the contents. |
| FR-13 | Caches | `~/Library/Caches` and web browser caches. |
| FR-14 | Developer files | Xcode DerivedData, Archives, and old simulators. Also `node_modules`, Rust `target/`, `.gradle`, and Docker images. |
| FR-15 | Downloads and installers | `.dmg`, `.pkg`, and `.zip` files in `~/Downloads`. |
| FR-16 | Device backups | iPhone and iPad backups in `~/Library/Application Support/MobileSync/Backup`. |
| FR-17 | Logs | `~/Library/Logs` and large `.log` files. |
| FR-18 | Trash | The space that the Trash uses. The user can empty the Trash from the app. |

For each file, the app shows the path, the size, the date of last change, and the category, with a short reason.

### 3.3 Review

| ID | Requirement |
|----|-------------|
| FR-20 | The user can sort the results by size, date, name, or category. The user can filter the results by category and by minimum size. |
| FR-21 | A map (treemap) shows which folders use the most space. |
| FR-22 | The user can show a file in Finder, or see a preview of it with Quick Look. |
| FR-23 | The user can select one file at a time, or all files in a category. Before the user confirms, the app shows the total space that the user will get back. |

### 3.4 Remove

| ID | Requirement |
|----|-------------|
| FR-30 | By default, the app moves files to the Trash, so that the user can get them back. |
| FR-31 | Permanent removal is available only if the user turns it on. The app then asks for a second confirmation. The second confirmation is always necessary, also to empty the Trash (FR-18). No setting can turn it off. |
| FR-32 | Before each removal, the user must confirm. The confirmation shows the number of files and the total size. |
| FR-33 | The app has a list of protected paths, for example system folders and the Documents folder. The app never removes these paths, even if the user selects them. Some paths are protected with all of their contents, for example the keychains and the Photos library. For other paths, only the folder itself is protected, for example the Documents folder: the user can remove the files in it. Refer to section 7 and to [architecture.md](architecture.md), section 3.6. |
| FR-34 | In Dry Run mode, the app shows what it will remove, but it does not change the disk. |
| FR-35 | The app records each removal in a local log: the time, the paths, the sizes, and the method. |
| FR-36 | After a removal, the app shows the space that the user got back. It also shows each file that it could not remove, with the reason. |

### 3.5 Permissions

| ID | Requirement |
|----|-------------|
| FR-40 | The app finds out if it has Full Disk Access. |
| FR-41 | If the app does not have Full Disk Access, it tells the user which folders it cannot scan. It then shows how to give access in System Settings → Privacy & Security → Full Disk Access. |

### 3.6 Settings

| ID | Requirement |
|----|-------------|
| FR-50 | The user can change these settings: the size limit, the age limit, the folders to skip, the categories to use, and the default removal method. |
| FR-51 | The app keeps the settings when it closes. |

### 3.7 AI Assistant

| ID | Requirement |
|----|-------------|
| FR-60 | **Explain.** The user can ask what a file or folder is, and which app made it. The AI tells the user if the removal is safe. It gives one of three risk levels: *safe*, *review*, or *keep*. |
| FR-61 | **Plain-language search.** The user can type a request, for example "videos larger than 1 GB that I did not open since 2023". The AI changes the request into the usual filters (FR-20). The user can then change these filters. |
| FR-62 | **Smart labels.** Some large items are not in a category of FR-10 to FR-18. The AI can give these items a category, a risk level, and a short reason. The rules of the app always have priority over the AI labels. |
| FR-63 | **Cleanup agent.** The user gives a goal, for example "Get back 50 GB. Do not touch my photos or ~/Work." The agent examines the disk with read-only tools, then gives a cleanup plan. The plan shows the size, the risk level, and the reason for each item. |
| FR-64 | **Read-only tools.** The agent can use only the read-only functions of the core layer. These functions show the largest items, the contents of a folder, file details, the project type (for example Cargo, npm, or Xcode build output), and duplicates. |
| FR-65 | **The AI cannot remove files.** The AI has no tool that removes, moves, or changes files. A plan only selects items in the review list. The user removes the items with the usual removal steps (FR-30 to FR-36), with confirmation and protected paths. |
| FR-66 | **Progress.** While the agent works, the app shows the item that the agent examines. The user can stop the agent at any time. |
| FR-67 | **Limits from the user.** The AI does not examine the folders that the user excludes in the goal or in the settings (FR-50). The app does not send data about these folders to the AI. |
| FR-68 | **Opt-in.** The AI features are off by default. When the user turns them on, the app shows which data it will send. |
| FR-69 | **API key.** The user gives a Claude API key. The app keeps the key in the system keychain, never in a plain-text file. |
| FR-70 | **Failure.** If the network or the AI service is not available, the app shows a clear message. Scan, review, and removal continue to work. |

## 4. Non-Functional Requirements

| ID | Requirement |
|----|-------------|
| NFR-1 | **Safety.** The app does not remove a file before the user confirms. By default, the user can get removed files back. |
| NFR-2 | **Speed.** A scan of a home folder with approximately 1 million files is complete in less than 60 seconds, on an Apple silicon Mac with an SSD. |
| NFR-3 | **Response.** The UI continues to respond during a scan. The scan does not run on the UI thread. |
| NFR-4 | **Memory.** A scan of 1 million files uses less than approximately 500 MB of memory. |
| NFR-5 | **Privacy and network.** Scan, review, and removal work without a network connection. The AI features (FR-60 to FR-70) need a connection to the Claude API. The app sends only file data, such as the path, name, size, date, and category. It never sends the contents of a file. The user can hide the user name and other parts of a path before the app sends them. The app does not collect usage data. |
| NFR-6 | **Platform.** The app runs on macOS 13 (Ventura) or later, on Apple silicon and Intel Macs. |
| NFR-7 | **Tests.** The core layer is a separate crate with no UI code. It has unit tests, and integration tests that use temporary folders. |
| NFR-8 | **Stability.** Files can change or disappear during a scan. The app must not stop because of this. |
| NFR-9 | **AI safety.** The app does not trust file names. The AI has no tool that removes or changes files (FR-65), so a dangerous file name cannot cause data loss. The core layer applies the protected paths, not the AI instructions. |
| NFR-10 | **AI cost.** The app shows the approximate number of tokens for each agent run. The agent stops when it gets to a limit. The user can change this limit. |

## 5. Related Documents

- [Architecture](architecture.md)
- [Milestones](milestones.md)
- [UI mockup](images/ui-mockup.svg)

## 6. Open Questions

- Which GUI framework do we use: Tauri, egui, or iced? Tauri gives the best visual result.
- Do we sell the app in the Mac App Store, or do we give a notarized download? The App Store sandbox limits access to the disk.
- If we sell the app, do we use our own server with our API key, or does each user give an API key (FR-69)?
- Must the rules for large files and old files (FR-10, FR-11) also select files in `~/Library`? Many of these files are data of apps, for example the disk image of a virtual machine. If the user removes one, the app can stop working. The other option is to skip `~/Library`, as the duplicate finder does. The cache and log rules continue to find their items in `~/Library`.

## 7. Decisions

| Date | Question | Decision | Reason |
|------|----------|----------|--------|
| 2026-12-02 | For old files (FR-11), do we use the date of last access or the date of last change? | We use the two dates. A file is old only if its date of last change and its date of last access are both older than the period. | With only the date of last change, the app shows files that the user opens but does not change, for example photos. macOS does not always record the date of last access correctly, and other programs can change it. With the two dates, an incorrect date of last access can only make a file look newer. The app then never shows a file that the user used. |
| 2026-12-14 | Does the second confirmation of a permanent removal (FR-31) also apply to "empty the Trash" (FR-18)? | Yes. Each permanent removal needs the second confirmation, and this includes "empty the Trash". No flag, setting, or front end can turn it off. "Empty the Trash" does not need the permanent-removal setting, because the user asks for it directly, as in Finder. | A permanent removal cannot be undone. The second confirmation is the last step that prevents an error. |
| 2026-12-15 | For the user folders (FR-33), for example `~/Documents`, does the app protect only the folder, or the folder and all of its contents? | Only the folder ("exact" protection). The user can remove the files in it. The app protects the folder and all of its contents ("tree" protection) only for data that makes the system or an app stop working if the user removes it: system folders, the keychains, the accounts, the calendars, iCloud Drive, Mail, Messages, the Photos library, `~/.ssh`, and `~/.gnupg`. | With tree protection for `~/Documents`, the user cannot remove a large old file in Documents, so the categories for large files and old files are much less useful. With exact protection, the user cannot remove the Documents folder. Each removal goes to the Trash by default (FR-30), so the user can get a file back after an error. |
