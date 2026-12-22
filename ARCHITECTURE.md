# TagWise — Rust Architecture

**Status:** Architecture agreed, implementation pending

## 1. Product vision

TagWise is a native Rust terminal application for music metadata management and file organization.

Its central principle:

**Producers propose changes; TagWise reviews, validates and applies them.**

The application focuses on:
- Reading and editing audio metadata.
- Renaming and moving files and folders.
- Managing embedded artwork.
- Removing metadata.
- Batch editing.
- Reviewing and applying proposed changes.
- Maintaining operation history and supporting rollback.

Music playback, online metadata fetching and duplicate detection are outside the initial scope.

## 2. Technology stack

| Layer | Technology |
|---|---|
| Language | Rust |
| Build system | Cargo workspace |
| TUI | Ratatui |
| Terminal backend | Crossterm |
| Metadata | Lofty |
| Database | SQLite |
| Database access | rusqlite |
| Serialization | Serde |
| Plugin SDK | tagwise-sdk |
| Plugin compilation | Cargo |
| Plugin execution | Standalone Rust executables |
| Plugin communication | Versioned JSON over stdin/stdout |
| Error handling | anyhow + thiserror |
| Logging | tracing |
| Testing | Cargo test |

Use a dedicated database worker to avoid blocking the TUI during database operations.

Tokio should only be introduced where asynchronous execution provides a concrete benefit.

## 3. Application behavior

The application launches directly into the TUI.

Examples:

- `tagwise` — interactive library selection.
- `tagwise ~/Music` — open or scan the specified folder.

There is no standalone CLI command interface.

## 4. Workspace structure

```text
tagwise/
├── Cargo.toml
├── Cargo.lock
├── crates/
│   ├── tagwise-core/
│   ├── tagwise-sdk/
│   ├── tagwise-producer-manager/
│   ├── tagwise-plugin-protocol/
│   ├── tagwise-metadata/
│   ├── tagwise-database/
│   ├── tagwise-filesystem/
│   ├── tagwise-operations/
│   └── tagwise-tui/
├── plugins/
│   └── built-in/
├── migrations/
├── tests/
├── fixtures/
├── docs/
└── README.md
```

### Crate responsibilities

- `tagwise-core`: domain models and application orchestration.
- `tagwise-sdk`: public API for Rust producer developers.
- `tagwise-producer-manager`: discovery, fingerprinting and compilation.
- `tagwise-plugin-protocol`: versioned producer communication.
- `tagwise-metadata`: Lofty integration.
- `tagwise-database`: SQLite repositories and migrations.
- `tagwise-filesystem`: scanning, path validation and filesystem operations.
- `tagwise-operations`: operation validation, application and rollback.
- `tagwise-tui`: Ratatui screens and interactions.

The executable entry point initializes the application and launches the TUI.

## 5. Plugin architecture

All external producers are written in Rust.

Each plugin is an independent Cargo project containing a `Cargo.toml` and Rust source files.

Default plugin directory:

`~/.config/tagwise/plugins/`

Plugins are discovered automatically. They can also be managed through the TUI.

### Plugin lifecycle

1. Discover plugin directories.
2. Read plugin metadata.
3. Calculate a build fingerprint.
4. Compare the fingerprint with the previous build.
5. Compile changed plugins using Cargo.
6. Validate plugin API compatibility.
7. Register available producers.
8. Expose producer arguments to the TUI.

Fingerprint inputs include source files, Cargo manifests, lockfiles, compiler version, target architecture and SDK/API version.

Do not recompile unchanged plugins.

### Plugin execution

Use standalone executables and a versioned JSON protocol over stdin/stdout.

Do not use Rust dynamic libraries as the default plugin mechanism because Rust's native ABI is not stable.

Plugins receive read-only library snapshots and return proposed operations.

Plugins are trusted local code and are not security sandboxes. The SDK must not expose direct filesystem modification APIs, but plugins running as the current user retain operating-system permissions.

### Producer responsibilities

Every producer defines:

- Unique name.
- Title.
- Description.
- Version.
- Tags/categories.
- API compatibility version.
- Argument definitions.
- Operation generation.

TagWise manages:

- Producer discovery.
- Enabled/disabled status.
- Execution order.
- Argument values.
- Compilation and version compatibility.
- Execution and error reporting.

### Execution model

Execute producers sequentially in user-defined order.

Later producers receive the projected library state resulting from earlier proposals.

Do not introduce parallel producer execution in the initial implementation.

## 6. Metadata engine

Use Lofty behind a dedicated metadata abstraction.

Required capabilities:

- Read metadata.
- Update metadata.
- Remove metadata.
- Preserve multiple values.
- Read and update embedded artwork.
- Support MP3, FLAC, M4A, MP4 and other supported formats.

Validate metadata round-tripping with actual audio fixtures before declaring format support.

The metadata abstraction should keep Lofty-specific types out of the core domain models.

## 7. Database

Use one SQLite database for all application data and registered libraries.

Default location:

`~/.local/share/tagwise/tagwise.db`

Initial tables:

- `libraries`
- `files`
- `file_metadata`
- `producers`
- `producer_arguments`
- `producer_order`
- `operation_batches`
- `operations`
- `operation_history`
- `backups`
- `settings`

Requirements:

- Foreign keys enabled.
- Versioned migrations.
- WAL mode.
- Atomic transactions.
- Indexed lookups.
- Recovery after interrupted operations.
- Complete metadata snapshots for indexed files.

Use database transactions to maintain consistency between operation states and their results.

## 8. Library management

Support multiple registered music libraries.

Examples:

- `~/Music`
- `/mnt/storage/Music`
- `/mnt/archive/music`

Scanning strategy:

1. Identify indexed files.
2. Compare filesystem metadata with cached records.
3. Re-read metadata for changed files.
4. Insert new files.
5. Mark missing files.
6. Update database records transactionally.

Use modification time and file size as inexpensive initial checks. Use content hashes where necessary to detect changes that timestamps alone cannot reliably identify.

Do not read entire audio files unnecessarily.

## 9. Operation engine

All modifications must pass through one centralized operation engine.

Supported operation types:

- UpdateTags
- RemoveTags
- RenameFile
- MoveFile
- RenameDirectory
- MoveDirectory
- UpdateArtwork
- RemoveArtwork

Every operation contains:

- Unique identifier.
- Library and target file references.
- Producer identifier.
- Operation type.
- Proposed values.
- Expected file state.
- Review status.
- Execution status.
- Previous values or backup reference.

### File conflict policy

If a file changes after scanning or proposal generation:

1. Validate the target path.
2. Check that the target still exists.
3. Compare its current state against the expected state.
4. Skip the conflicting operation.
5. Record the conflict.
6. Continue with other independent operations.

Never overwrite unexpected external modifications automatically.

### Safety requirements

- Validate all target paths against the registered library root.
- Detect rename and move collisions.
- Prevent accidental overwrites.
- Use temporary files and atomic replacement where supported.
- Handle cross-filesystem moves explicitly.
- Keep database state consistent with actual filesystem results.
- Revalidate before applying operations.

## 10. History and rollback

Support both individual-operation undo and entire-batch rollback.

Use hybrid storage:

### SQLite snapshots

Store previous metadata values for ordinary tag changes and removals.

### Physical backups

Use physical backup copies for destructive operations where restoring the original file is necessary, particularly embedded artwork changes.

Store backups under:

`~/.local/share/tagwise/backups/`

Use unique batch directories and maintain references in SQLite.

### Batch states

- Prepared
- Applying
- Applied
- Partially Applied
- Failed
- Reverted
- Partially Reverted

Rollback must validate the current file state before restoring anything.

Never blindly overwrite files modified externally after TagWise applied its changes.

Undo operations must themselves be recorded in history.

## 11. TUI

Initial screens:

1. Welcome and library selection.
2. Library overview.
3. Scanning progress.
4. Producer selection.
5. Producer configuration.
6. Operation review.
7. Apply progress.
8. Operation history.
9. Plugin management.
10. Settings.

Keyboard navigation should support:

- Arrow keys.
- Vim navigation.
- Enter and Escape.
- Multi-selection.
- Contextual shortcuts.

Keep business logic independent of Ratatui.

## 12. Core workflow

`Select Library → Scan → Select Producers → Configure → Generate Proposals → Review → Apply → Save History`

Producers only generate proposals. The application owns validation, execution, persistence and rollback.

## 13. Testing

Required tests:

- Metadata round-tripping.
- Multi-value artist tags.
- Filename and path normalization.
- Plugin discovery.
- Plugin compilation and fingerprint invalidation.
- Plugin protocol compatibility.
- Invalid plugin responses.
- SQLite migrations.
- Multiple library registration.
- Scan synchronization.
- Operation conflict detection.
- Rename and move collisions.
- Interrupted batch recovery.
- Individual rollback.
- Batch rollback.
- Artwork preservation.
- Backup integrity.

Use actual audio fixtures for metadata integration tests.

## 14. Implementation order

1. Cargo workspace and domain models.
2. SQLite database and migrations.
3. Filesystem and scanning.
4. Lofty integration.
5. Operation engine and safety checks.
6. History and rollback.
7. Plugin SDK and protocol.
8. Producer manager and Cargo compilation.
9. Built-in producers.
10. Ratatui interface.
11. Integration testing and packaging.

## 15. Non-negotiable principles

1. No JavaScript or TypeScript runtime.
2. No unnecessary CLI layer.
3. No plugin-controlled direct file modifications through the SDK.
4. No automatic overwriting of conflicting files.
5. Every proposed modification must be reviewable.
6. All file modifications go through the centralized operation engine.
7. All applied changes must be recorded.
8. Rollback must be conflict-aware.
9. The core must be testable independently of the TUI.
10. Preserve existing TagWise behavior unless a deliberate improvement is specified.
