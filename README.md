# Mac Storage Optimizer

Mac Storage Optimizer is a desktop app for macOS. It finds large and unwanted files on the disk. It then helps the user remove these files safely. We write the app in Rust.

![Main window mockup](docs/images/ui-mockup.svg)

## Functions

- **Scan.** The app scans a folder, the home folder, or a full volume. It shows the real disk space that each file and folder uses.
- **Categories.** The app puts each file into a category. The categories are large files, old files, duplicates, caches, developer files, installers, device backups, logs, and Trash.
- **Review.** The app shows a map of the space that each folder uses. It also shows a list of files. The user can sort and filter this list. The user can show a file in Finder or see a preview of the file (Quick Look).
- **Safe removal.** By default, the app moves files to the Trash. The user must confirm each removal. The app never removes a protected path. A Dry Run mode and a removal log are also available.
- **AI assistant.** This function is optional. The AI uses Claude to explain files and to find files from a plain-language request. It also makes cleanup plans. The user can use the Anthropic API or Claude Code. The AI can only select files. It cannot remove files.

The AI functions are off by default. The app never sends the contents of a file. Scan, review, and removal work without a network connection.

## Status

The project is in early development. The documents below give the design. The code is not ready for use. Refer to the [milestones](docs/milestones.md) for the progress.

## System Requirements

- macOS 13 (Ventura) or later.
- An Apple silicon Mac or an Intel Mac.
- The Rust toolchain (edition 2024).

## Build and Test

1. Build the app:

   ```sh
   cargo build
   ```

2. Run the tests:

   ```sh
   cargo test
   ```

## Command-Line Tool

The `cli` crate gives the command `mso`. Use it to test the core functions before the GUI is complete.

- To show the largest files and folders in the home folder:

  ```sh
  cargo run --release -p mso-cli -- scan
  ```

- To show the items of each category, with the reason for each item:

  ```sh
  cargo run --release -p mso-cli -- review
  ```

- To also find duplicates, add `--duplicates`. To show all options, add `--help`.

- To move files or folders to the Trash:

  ```sh
  cargo run --release -p mso-cli -- remove PATH...
  ```

- To move all items of one or more categories to the Trash, for example the caches:

  ```sh
  cargo run --release -p mso-cli -- clean --category cache
  ```

- To empty the Trash:

  ```sh
  cargo run --release -p mso-cli -- empty-trash
  ```

Each of these commands shows the items, the number of files, and the total size. It then asks you to confirm. To see the items and change nothing, add `--dry-run`. The commands never remove a protected path, for example `~/Documents` or `~/Library/Keychains`. Each removal is recorded in `~/Library/Application Support/MacStorageOptimizer/removals.jsonl`.

## Documents

| Document | Contents |
|----------|----------|
| [Requirements](docs/requirements.md) | The purpose, scope, requirements, and open questions. |
| [Architecture](docs/architecture.md) | The crates, modules, data flow, LLM backends, safety rules, and tests. |
| [Milestones](docs/milestones.md) | The work in eight milestones. Each milestone has boxes to record the progress. |
| [Benchmarks](docs/benchmarks.md) | The speed and the memory of the scanner, the classifier, and the duplicate finder, compared with NFR-2 and NFR-4. |
| [Architecture diagram](docs/images/architecture.svg) | A diagram of the layers and their connections. |
| [UI mockup](docs/images/ui-mockup.svg) | The main window, with sample data. |
