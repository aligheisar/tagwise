# TagWise --- Implementation Roadmap

**Status:** Proposed implementation sequence\
**Architecture reference:** [`ARCHITECTURE.md`](./ARCHITECTURE.md)\
**Build system:** Cargo workspace\
**Primary rule:** Complete and verify each phase before starting the
next.

This roadmap breaks the TagWise architecture into incremental phases
that an implementation agent can execute independently.
`ARCHITECTURE.md` is the source of truth for product scope, technology
choices, crate responsibilities, plugin design, database design,
operation safety, history, rollback, and non-negotiable principles.

If this roadmap and `ARCHITECTURE.md` appear to conflict, stop and
report the discrepancy rather than silently choosing a direction.

------------------------------------------------------------------------

## How the agent should work

For every phase:

1.  Read the relevant sections of `ARCHITECTURE.md` before changing
    code.
2.  Inspect the existing repository and tests; preserve useful behavior.
3.  Implement only the scope of the current phase.
4.  Add or update tests alongside the implementation.
5.  Run formatting, linting, tests, and relevant integration checks.
6.  Update documentation and record important decisions.
7.  Review the diff for unrelated changes, unsafe filesystem behavior,
    and incomplete error handling.
8.  Report what changed, commands/tests run, results, known limitations,
    and the next phase's prerequisites.

Do not implement future phases early merely because doing so seems
convenient. Small interfaces needed by later phases are fine, but avoid
speculative abstractions.

### Definition of done for every phase

A phase is complete only when:

-   Its acceptance criteria are met.
-   Tests covering the new behavior pass.
-   Existing relevant tests still pass.
-   No known data-loss or overwrite path has been introduced.
-   Public interfaces and configuration are documented.
-   The repository builds from a clean checkout, to the extent supported
    by the current phase.

------------------------------------------------------------------------

# Phase 0 --- Repository audit and migration baseline

**Goal:** Understand the existing TagWise implementation and establish a
reliable baseline before replacing it.

### Work

-   Inspect the current TypeScript/Bun implementation, repository
    structure, dependencies, tests, and CI.
-   Map existing behavior to the architecture in `ARCHITECTURE.md`.
-   Identify existing cache formats, producer contracts, operation
    types, file formats, and user-facing workflows.
-   Record behavior that must be preserved and known gaps that require
    deliberate decisions.
-   Establish representative audio fixtures for supported formats.
-   Record baseline tests and current failures without masking them.

### Deliverables

-   A short migration inventory in `docs/migration-inventory.md`.
-   A behavior/feature parity checklist.
-   A fixture inventory and test strategy.
-   A list of unresolved architectural questions, if any.

### Acceptance criteria

-   The agent can explain the current scan → producer → review → apply
    workflow.
-   Existing behavior is mapped to planned Rust components.
-   No production code has been removed or replaced in this phase.
-   The baseline test status is documented.

------------------------------------------------------------------------

# Phase 1 --- Cargo workspace and application skeleton

**Goal:** Establish the Rust project structure and a buildable
application shell.

### Work

-   Create the Cargo workspace and crates specified in
    `ARCHITECTURE.md`.
-   Add a minimal executable entry point.
-   Add the initial Ratatui/Crossterm application shell.
-   Establish shared error handling, logging, configuration loading, and
    application shutdown behavior.
-   Add formatting and linting configuration.
-   Set up CI for formatting, linting, and workspace tests.
-   Keep the TUI minimal; do not build the complete workflow yet.

### Deliverables

-   Cargo workspace and lockfile.
-   Compilable `tagwise` executable.
-   Minimal TUI that starts and exits cleanly.
-   CI workflow and contributor/developer instructions.

### Acceptance criteria

-   `cargo build --workspace` succeeds.
-   `cargo test --workspace` succeeds.
-   The executable launches the TUI without requiring Bun or Node.js.
-   Terminal state is restored correctly after normal exit and handled
    errors.
-   Crate dependency direction is documented and does not create
    circular dependencies.

------------------------------------------------------------------------

# Phase 2 --- Core domain model and plugin-independent contracts

**Goal:** Define the stable domain types used by the database, metadata
layer, producer system, operation engine, and TUI.

### Work

-   Define library, indexed file, metadata snapshot, producer, producer
    argument, operation, operation batch, review status, execution
    status, and conflict models.
-   Define supported operation variants: tag updates/removals, file and
    directory rename/move, and artwork updates/removals.
-   Define typed producer arguments and validation rules.
-   Define expected file state and conflict information.
-   Define stable identifiers and serialization rules.
-   Keep domain types independent of Ratatui, SQLite implementation
    details, and Lofty-specific types.

### Deliverables

-   Core domain types.
-   Serialization/deserialization tests.
-   Domain invariants and API documentation.

### Acceptance criteria

-   All planned operation types have explicit typed representations.
-   Invalid argument values and malformed operations can be rejected.
-   Domain models can be serialized and deserialized consistently.
-   Core domain crates do not depend on presentation or storage
    implementation crates.

------------------------------------------------------------------------

# Phase 3 --- SQLite database and migrations

**Goal:** Implement persistent local storage for all TagWise application
data.

### Work

-   Integrate SQLite using the selected database approach in
    `ARCHITECTURE.md`.
-   Create versioned migrations for libraries, files, metadata
    snapshots, producers, producer arguments, producer ordering,
    operation batches, operations, history, backups, and settings.
-   Enable foreign keys and configure WAL mode.
-   Implement database initialization and migration handling.
-   Implement repositories for the initial domain models.
-   Add transaction boundaries and database error handling.
-   Define backup metadata and retention-related fields; do not delete
    backups automatically without an explicit policy.

### Deliverables

-   Initial migration set.
-   Database initialization and migration runner.
-   Repository interfaces and implementations.
-   Database test fixtures.

### Acceptance criteria

-   A new database initializes successfully.
-   Existing databases migrate to the latest schema.
-   Foreign key constraints are enforced.
-   Repository operations persist and retrieve all required fields.
-   Transaction rollback works when a multi-step database operation
    fails.
-   Tests cover migration, constraints, persistence, and reopening the
    database.

------------------------------------------------------------------------

# Phase 4 --- Filesystem abstraction and library registration

**Goal:** Register multiple music libraries and implement safe
filesystem discovery.

### Work

-   Implement library registration, listing, selection, and removal from
    the application database.
-   Normalize and validate library paths.
-   Implement recursive directory traversal and supported-file
    filtering.
-   Handle unreadable directories, symlinks, permission errors, and
    disappearing files explicitly.
-   Store file identity/path information and inexpensive filesystem
    attributes such as size and modification time.
-   Define how missing files are represented without immediately
    destroying historical references.
-   Prevent operations from escaping the registered library root.

### Deliverables

-   Filesystem abstraction.
-   Library registration service.
-   Directory scanner.
-   Tests using temporary directory trees.

### Acceptance criteria

-   Multiple libraries can be registered and selected.
-   Scanning identifies supported audio files.
-   Permission and I/O errors are reported without crashing the
    application.
-   Path validation rejects traversal and out-of-root targets.
-   Missing files are represented consistently.
-   Symlink behavior is explicit, tested, and documented.

------------------------------------------------------------------------

# Phase 5 --- Lofty metadata integration

**Goal:** Implement reliable metadata reading and writing behind a
TagWise-owned abstraction.

### Work

-   Integrate Lofty behind the metadata crate interface.
-   Read common tags and preserve multiple values.
-   Support the formats listed in `ARCHITECTURE.md`, validating actual
    Lofty capabilities rather than assuming uniform support.
-   Read embedded artwork and expose the required artwork metadata.
-   Implement tag updates, tag removals, artwork replacement, and
    artwork removal.
-   Preserve unrelated metadata and artwork when editing other fields.
-   Define unsupported-tag and unsupported-format behavior.
-   Add round-trip tests using real audio fixtures.

### Deliverables

-   Metadata reader/writer abstraction.
-   Lofty adapter.
-   Format capability documentation.
-   Audio fixture integration tests.

### Acceptance criteria

-   Supported fixtures can be read and written successfully.
-   Multiple artist/album-artist values are preserved correctly.
-   Editing one field does not unintentionally erase unrelated fields.
-   Artwork operations behave as documented.
-   Unsupported operations return clear errors rather than silently
    losing data.
-   Round-trip tests verify the resulting file, not just mocked return
    values.

------------------------------------------------------------------------

# Phase 6 --- Library indexing and synchronization

**Goal:** Build and maintain complete metadata snapshots in SQLite.

### Work

-   Connect filesystem scanning, metadata reading, and database
    repositories.
-   Insert newly discovered files.
-   Update snapshots for changed files.
-   Mark missing files without losing operation history.
-   Use size and modification time as inexpensive change indicators.
-   Use content hashing where needed for reliable identity/conflict
    detection.
-   Make scan updates transactional or safely resumable.
-   Report scan progress and errors through an application-level event
    interface.

### Deliverables

-   Library synchronization service.
-   Persistent metadata index.
-   Scan result and progress models.

### Acceptance criteria

-   First scan indexes a library and stores metadata snapshots.
-   An unchanged second scan avoids unnecessary metadata reads.
-   Changed files have their snapshots refreshed.
-   New and missing files are represented correctly.
-   Interrupted scans do not leave inconsistent database records.
-   Multiple libraries remain isolated in queries and updates.

------------------------------------------------------------------------

# Phase 7 --- Operation engine and conflict safety

**Goal:** Implement the central mechanism through which every file
modification must pass.

Linux is the initial mutation target. Cross-filesystem moves and hard-linked
metadata edits may be rejected safely. Validation is not atomic against
external processes; uncertain or interrupted operations remain journaled for
Phase 8 reconciliation. Backup retention and recovery are deferred to Phase 8.

### Work

-   Implement validation and execution for every operation type.
-   Validate library membership, paths, source existence, destination
    collisions, and operation compatibility.
-   Capture the expected file state when proposals are generated.
-   Revalidate immediately before applying an operation.
-   Apply the agreed conflict policy: **skip the conflicting operation,
    record the conflict, and continue with independent operations**.
-   Prevent silent overwrites.
-   Use safe temporary-file and replacement strategies where supported.
-   Handle cross-filesystem moves explicitly.
-   Keep operation execution results distinct from proposal/review
    status.
-   Record per-operation success, failure, and conflict details.

### Deliverables

-   Central operation engine.
-   Validation layer.
-   Conflict model and reporting.
-   Filesystem operation integration tests.

### Acceptance criteria

-   All supported operation types pass through the centralized engine.
-   Out-of-library paths and destination collisions are rejected.
-   An externally changed file is skipped and reported.
-   Independent operations continue after a conflict.
-   Failed operations are accurately represented.
-   No operation is marked successful before its filesystem effect is
    verified.
-   Tests cover partial failures and unsafe path scenarios.

------------------------------------------------------------------------

# Phase 8 --- Operation history, backups, and rollback

**Goal:** Make applied changes auditable and reversible.

### Work

-   Implement operation batches and persistent history.
-   Store previous metadata values in SQLite for ordinary tag changes.
-   Implement physical backups for destructive operations where
    restoring the original file is necessary, especially artwork
    modifications.
-   Store backup references, integrity information, and batch
    relationships in SQLite.
-   Implement individual-operation undo.
-   Implement whole-batch rollback.
-   Record undo as a new history event.
-   Validate current state before rollback.
-   Skip and report rollback conflicts rather than overwriting later
    external changes.
-   Implement recovery for batches interrupted during application or
    rollback.
-   Define safe backup cleanup behavior; do not remove backups that are
    still required by retained history.

### Deliverables

-   History service.
-   Backup manager.
-   Individual undo.
-   Batch rollback.
-   Crash-recovery tests.

### Acceptance criteria

-   Previous metadata values can be restored.
-   Destructive changes can be restored from verified backups.
-   Individual and batch rollback work.
-   Rollback refuses to overwrite externally modified files.
-   Undo actions remain visible in history.
-   Interrupted batches can be reconciled without falsely claiming
    success.
-   Backup integrity is checked before restoration.

------------------------------------------------------------------------

# Phase 9 --- Producer SDK and protocol

**Goal:** Establish the stable Rust API and process communication
contract for producers.

### Work

-   Implement the public `tagwise-sdk` crate.
-   Define producer metadata, tags, typed arguments, library snapshots,
    and operation output.
-   Define a versioned JSON request/response protocol.
-   Define protocol errors, diagnostics, timeouts, and output limits.
-   Ensure plugin output is validated by the core before becoming
    operations.
-   Keep plugins unable to modify files through the SDK.
-   Add an example producer and SDK documentation.
-   Define compatibility rules between the application, SDK, and plugin
    protocol.

### Deliverables

-   Public SDK crate.
-   Protocol crate.
-   Example producer.
-   Plugin author documentation.
-   Protocol compatibility tests.

### Acceptance criteria

-   A standalone Rust producer can compile against the SDK.
-   TagWise can exchange requests and responses with it.
-   Invalid or incompatible responses are rejected safely.
-   Producer arguments are typed and validated.
-   Plugin output cannot bypass operation validation.
-   Protocol version mismatches produce actionable errors.

------------------------------------------------------------------------

# Phase 10 --- Producer manager and automatic compilation

**Goal:** Discover, build, register, and execute Rust plugins
automatically.

### Work

-   Discover plugins in the configured plugin directory and built-in
    plugin locations.
-   Support TUI-based management and manual directory installation.
-   Read plugin manifests and metadata.
-   Calculate fingerprints from source, manifests, lockfiles, compiler
    version, target, and SDK/API version.
-   Compile only changed plugins using Cargo.
-   Store build artifacts in an application-managed build directory.
-   Capture compiler diagnostics and present useful errors.
-   Validate plugin API compatibility.
-   Register valid producers and persist user configuration.
-   Handle missing compiler, failed builds, removed plugins, and invalid
    manifests.
-   Treat locally installed plugins as trusted, while retaining process
    timeouts and resource/output limits for reliability.

### Deliverables

-   Plugin discovery.
-   Build fingerprinting.
-   Cargo build integration.
-   Producer registry.
-   Plugin diagnostics.

### Acceptance criteria

-   New plugins are discovered automatically.
-   Unchanged plugins are not rebuilt.
-   Source or dependency changes trigger a rebuild.
-   Compiler errors do not crash TagWise.
-   Invalid plugins do not prevent other valid plugins from loading.
-   Producer configuration survives application restarts.
-   Plugin removal is handled without corrupting operation history.

------------------------------------------------------------------------

# Phase 11 --- Built-in producers

**Goal:** Port existing TagWise producers and establish examples for the
new ecosystem.

### Work

-   Port Split Artist Tags.
-   Port Combine Artist Tags.
-   Port Remove Remix Tag.
-   Port Remix Tag.
-   Port Renamer.
-   Preserve existing supported-format behavior and documented edge
    cases.
-   Define producer tags/categories and user-configurable arguments.
-   Add additional built-ins only when they fit the agreed
    metadata-management scope.

### Deliverables

-   Built-in Rust producer projects.
-   Producer regression tests.
-   Updated producer documentation.

### Acceptance criteria

-   Existing producer behavior is preserved unless a documented
    improvement is intentional.
-   Producers return proposals only.
-   Producer order affects projected library state as specified.
-   Arguments are validated before execution.
-   Tests cover edge cases and format-specific behavior.

------------------------------------------------------------------------

# Phase 12 --- Ratatui application

**Goal:** Build the complete terminal workflow on top of the finished
application services.

### Work

Implement screens:

1.  Welcome and library selection.
2.  Library overview.
3.  Scanning progress.
4.  Producer selection.
5.  Producer configuration.
6.  Operation review.
7.  Apply progress.
8.  Operation history.
9.  Producer management (integrated into producer selection).
10. Settings.

Implement: - Keyboard navigation and contextual shortcuts. - Vim
navigation. - Producer enable/disable. - Producer ordering. - Dynamic
argument controls. - Operation selection, modification, acceptance, and
rejection. - Conflict and error presentation. - Individual and batch
rollback interfaces. - Responsive layout and terminal resize handling. -
Application-level progress and status messages.

### Deliverables

-   Complete Ratatui application.
-   Keyboard shortcut reference.
-   TUI interaction tests where practical.

### Acceptance criteria

-   The complete workflow is usable without a separate CLI.
-   Business logic remains outside the TUI.
-   Long-running work does not freeze terminal interaction.
-   Errors and conflicts are understandable.
-   Terminal state is restored on exit.
-   Existing user configuration is persisted.

------------------------------------------------------------------------

# Phase 13 --- Integration, reliability, and release

**Goal:** Verify the complete application and prepare it for normal use.

### Work

-   Run end-to-end workflows against real audio fixtures.
-   Investigate safe editing of MP3s with blank or malformed ID3v1 year
    fields, preserving existing metadata; see `docs/metadata.md`.
-   Test multiple libraries.
-   Test plugin discovery, compilation, execution, failure, and updates.
-   Test operation application and rollback.
-   Test external file changes and conflict handling.
-   Test crash recovery during batches.
-   Audit backup retention and recovery behavior.
-   Review database migrations and corruption/error handling.
-   Measure startup, scan, producer, and metadata-write performance.
-   Add release builds and Linux packaging appropriate to the project.
-   Update README, installation instructions, plugin author
    documentation, and troubleshooting guidance.

### Deliverables

-   End-to-end test suite.
-   Release build configuration.
-   Installation and usage documentation.
-   Plugin author guide.
-   Release checklist.

### Acceptance criteria

-   Clean builds and tests pass.
-   Core workflows work on real music libraries.
-   No known path silently overwrites conflicting user changes.
-   Rollback and crash recovery have been tested.
-   Plugin failures are isolated from the main application.
-   Installation and startup instructions are reproducible.

------------------------------------------------------------------------

## Cross-phase engineering rules

These rules apply throughout the roadmap:

1.  **No JavaScript or TypeScript runtime.** Plugins are written and
    compiled in Rust.
2.  **No separate CLI layer.** The executable launches the TUI, with an
    optional startup folder argument.
3.  **No direct plugin file modifications through the SDK.** Plugins
    return proposed operations only.
4.  **No silent conflict overwrites.** Skip and report conflicting
    operations.
5.  **All modifications use the operation engine.**
6.  **All applied changes are recorded.**
7.  **Rollback is conflict-aware.**
8.  **Database migrations are versioned from the beginning.**
9.  **The core is independently testable without Ratatui.**
10. **Preserve existing behavior unless a deliberate change is
    documented.**
11. **Do not introduce parallel producer execution in the initial
    version.**
12. **Do not start a later phase while the current phase has unresolved
    correctness or data-safety failures.**

## Final completion criteria

TagWise is ready for its first stable release when:

-   Users can register and switch between multiple music libraries.
-   Library scans maintain reliable SQLite metadata snapshots.
-   Built-in and external Rust producers can be discovered, compiled,
    configured, ordered, and executed.
-   Producers generate proposals without directly modifying files.
-   Users can review and selectively apply operations.
-   Conflicts are skipped and reported.
-   Applied changes have persistent history.
-   Individual operations and complete batches can be rolled back
    safely.
-   Artwork and metadata operations pass real-file integration tests.
-   The complete application runs as a native Rust executable with a
    Ratatui interface.
