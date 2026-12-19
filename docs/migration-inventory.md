# Migration inventory: TypeScript/Bun to Rust

Phase 0 baseline, 2026-12-19. This document describes the repository before Rust implementation; no production code was changed.

## Repository and build

The project is a private Bun ESM application. `src/main.ts` is the entry point; application code is organized into services, repositories, types, utility libraries, and an OpenTUI/React interface. Dependencies include `taglib-wasm`, OpenTUI, Optique, React, and Biome. There is no Cargo workspace, `docs/` previously did not exist, and no audio fixture directory or fixture audio files were found. CI is defined in `.github/workflows/ci.yml` (Bun-oriented). The README requires Bun 1.3+ and documents both the TUI and CLI commands.

The architecture target replaces the runtime and interface with Rust, Cargo, Ratatui/Crossterm, Lofty and rusqlite. Architecture specifies a TUI-only launch flow; current README also documents `scan`, `cache`, and producer-scaffolding CLI subcommands. This is a migration decision to resolve, as is whether to retain producer source compatibility (current JS/TS ESM plugins versus Rust executables).

## Current workflow and components

1. **Scan:** `scanner.service.ts` coordinates recursive discovery and TagLib metadata reads. The TUI can start a scan or select a cached root. The CLI exposes scanning as well. Filesystem concurrency is configurable; scan errors are represented per item.
2. **Cache:** `library.repository.ts` stores a serialized library snapshot per normalized root beneath `$XDG_CACHE_HOME/tagwise/libraries` (default `~/.cache`). Cache listing reports item and error counts. Individual/all cache purge is supported. Writes are atomic and owner-only per README. This is a filesystem JSON cache, not a database; schema/version compatibility and future import/migration policy need decisions.
3. **Producers:** built-ins live in `src/lib/producers`; user `.js`, `.mjs`, and `.ts` ESM modules load from `$XDG_CONFIG_HOME/tagwise/producers`. Producer contracts define identity, version, optional description/arguments, and async `produce(library,args)`. Loading isolates invalid producers. Execution is sequential in selected order; a mutable projected snapshot is passed to each later producer. Current built-ins include split/combine artist tags, set album artist, remix-tag removal/addition, and renamer. Producer creation scaffolds typed TypeScript files through the CLI.
4. **Review:** operations are rename, tag-update, or custom payloads, with `producedBy` and optional metadata. Pipeline attaches source file path, producer name, and previous tag values for updates, filters no-op proposals, and projects changes. Review state supports acceptance/rejection, modification, ordering, and file/folder grouping. The operation union has a `custom` type, but apply only executes rename and tag-update.
5. **Apply:** approved operations pass through `operation-apply.service.ts`; it checks library-root containment and duplicate rename targets, then invokes rename and TagLib tag writing. It reports success/failure counts and errors. Tag writes have configurable concurrency and batch size. There is no persistent operation history, rollback, SQLite, or conflict check against a proposal-time expected file state identified in this audit.
6. **TUI and CLI:** OpenTUI screens cover welcome/library selection, scan, producer selection/configuration, review, and apply. Optique provides CLI commands including scan/cache/producer operations. Logging is structured and configurable.

## Behavior and Rust mapping

| Existing behavior/data | Current implementation | Planned Rust destination | Migration note |
|---|---|---|---|
| Library root and scan snapshot | `Library` with root, `cachedAt`, `FolderScanItem[]` | core domain + filesystem scanner + database snapshots | Preserve item-level errors and normalized roots. |
| Cache identity and persistence | Per-root JSON cache; atomic write | database library/file/snapshot tables | Define schema version and whether/how old caches import. |
| Audio metadata reads/writes | `taglib-wasm` via tag writer/runtime | `tagwise-metadata` adapter over Lofty | Must verify tag normalization and format round-tripping with real files. |
| Producer identity/config/order | Built-in classes and ESM modules; order/arguments currently selected in TUI | SDK, protocol, manager, persisted producer configuration | Rust plugins are a deliberate compatibility break unless a transition is designed. |
| Proposals | rename, tag-update, custom | typed operation variants in core/operations | Architecture also plans removals, moves, directory operations, and artwork, absent from current executable apply path. |
| Review decisions | in-memory accepted/rejected/modified state | core review model + TUI | Current review state is not durable across process exit. |
| Apply safety | root containment, duplicate rename target, dependency adapters | centralized operation engine | Add collision/external-change checks, execution state, and durable result records as later phases. |
| History/rollback | none found | operations/database/history/backups | New functionality, not parity behavior. |
| User interface | OpenTUI/React workflow | Ratatui/Crossterm workflow | Preserve navigation, producer controls, review grouping/modification, and progress where practical. |
| Logging/config | structured logger, XDG paths and concurrency env vars | tracing/config in app shell | Decide compatible config names and data directory migration. |

## Fixture inventory and test strategy

No checked-in audio fixtures were found. Existing tests use synthetic library records, temporary directory trees, and injected operation adapters; they establish unit and workflow behavior but do not validate actual audio metadata round-trips. The current supported/claimed producer formats include FLAC, MP3, M4A, and MP4; the README explicitly names those for split artist tags. Treat format capability as unverified until real-file tests.

Phase 5 should establish small, redistributable fixtures (or generated fixtures with documented provenance and licensing) covering MP3/ID3, FLAC/Vorbis comments, and M4A/MP4 atoms, including multi-value artist/album-artist tags and artwork. Validate read, single-field edit preserving unrelated fields, removal, artwork behavior, and reopen/read-back. WAV may be considered only after architecture/product scope confirms it. Keep scanner/path/producer/operation tests on generated temporary files and reserve binary fixtures for metadata integration tests.

## Parity checklist

- [x] Folder scan and per-file metadata/error representation.
- [x] Cached library list/load/delete and atomic cache persistence.
- [x] Sequential producers with projected state and typed argument definitions.
- [x] Built-in artist, album-artist, remix, and rename producer behavior identified.
- [x] Operation review, ordering, modification, and selection behavior identified.
- [x] Root path and duplicate rename checks identified in apply path.
- [ ] Persistent library registration/database snapshots (not present today).
- [ ] Expected-state conflict detection and operation history/rollback (not present today).
- [ ] Tag removals, moves, directory operations, artwork operations (not represented by current supported operation union/apply path).
- [ ] Rust plugin compatibility/migration policy (unresolved).
- [ ] Real audio fixture round-trip baseline (no fixtures today).

## Baseline status

Command: `bun test` (Bun 1.3.14), run 2026-12-19. Result: **77 pass, 0 fail, 275 assertions across 16 files**. This command runs the discovered suite, including CLI integration tests. No failures were observed. CI workflow is `.github/workflows/ci.yml`; separate CI status was not queried. Audio-format integration coverage is absent, so the passing baseline does not establish metadata fidelity on real files.

## Open architectural questions

1. Should Rust migration import existing JSON caches and producer configuration, and how should cache schema/versioning work?
2. Are existing JS/TS producers intentionally unsupported after migration, or is a transition/import path required?
3. Which CLI behaviors are retained as TUI startup-folder conveniences, given the architecture's no-CLI rule?
4. Which formats are release commitments (especially M4A/MP4 and WAV), and which metadata frames/atoms and multi-value conventions must be preserved?
5. What licensing/provenance constraints apply to checked-in audio fixtures, and can fixtures be generated in CI?
6. Current apply checks containment and duplicate rename targets but does not visibly perform proposal-time state revalidation. Should all operation kinds use a content hash, or a size/mtime baseline with selective hashing?
