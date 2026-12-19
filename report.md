# Tagwise Project Exploration Report

Date: 2026-11-14

## Scope and Summary

Three read-only exploration subagents examined the core architecture, CLI/TUI
workflows, and tests/tooling. Their findings were consolidated with local
verification. This report describes the current working tree, including existing
uncommitted producer and TUI changes, rather than a released version or clean
commit. No application code was changed for this report.

Tagwise is a Bun/TypeScript application for scanning music libraries, generating
proposed metadata and filename changes, reviewing them in a terminal interface,
and applying approved operations. Its central design is a projected library:
later producers see earlier proposals without those proposals being written to
disk during generation.

The architecture separates presentation, workflow services, persistence, and
domain state. All locally executed checks passed. The most useful follow-ups are
aligning test scripts with test discovery, making custom-producer argument support
consistent, and strengthening tests around real audio writes and interactive UI.

## Stack and Entry Points

Versions below are declared in [package.json](package.json), not an inventory of
installed dependency versions.

| Area | Implementation | Starting Point |
| --- | --- | --- |
| Runtime | Bun, TypeScript ESM | [src/main.ts](src/main.ts) |
| Command line | Optique 1.3.6 | [src/presentation/cli.ts](src/presentation/cli.ts) |
| Terminal UI | React 19.3.1, OpenTUI 0.8.4 | [src/presentation/tui/app.tsx](src/presentation/tui/app.tsx) |
| Audio metadata | taglib-wasm 2.4.1 | [src/services/taglib-runtime.service.ts](src/services/taglib-runtime.service.ts) |
| Type checking | TypeScript 7.0.2, strict checking | [tsconfig.json](tsconfig.json) |
| Formatting and lint | Biome 2.6.7 | [biome.json](biome.json) |

TypeScript enables `noUncheckedIndexedAccess` and uses `#/` for source imports and
`@/` for TUI imports. Containers construct shared service/repository instances.
Presentation code generally delegates scanning, producer execution, and writes
to workflow services.

## Architecture and Data Flow

1. **Scan or reuse a cache.** [src/services/scanner.service.ts](src/services/scanner.service.ts)
   expands and normalizes a folder path, verifies the directory, and checks for
   filesystem changes before reusing a cache. New scans use taglib-wasm, retain
   individual file errors, support cancellation, and persist a library snapshot.
2. **Persist the library.** [src/repositories/library.repository.ts](src/repositories/library.repository.ts)
   encodes normalized roots into cache filenames, validates loaded data, and
   restores serialized errors. Writes use temporary files followed by rename;
   newly created directories and files request owner-only permissions.
3. **Load producers.** [src/containers/producer.container.ts](src/containers/producer.container.ts)
   registers built-ins, then custom modules loaded by
   [src/services/producer-loader.service.ts](src/services/producer-loader.service.ts).
   Custom files are loaded in stable filename order. Broken modules are logged
   and skipped; duplicate registration cannot replace a built-in.
4. **Generate proposals.** [src/services/producer-pipeline.service.ts](src/services/producer-pipeline.service.ts)
   runs selected producers sequentially, resolves arguments, filters no-op
   changes, records provenance and previous values, and updates the projected
   library implemented by [src/lib/mutable-library.ts](src/lib/mutable-library.ts).
5. **Review operations.** [src/lib/operations/operation-state.ts](src/lib/operations/operation-state.ts)
   manages accepted/rejected states, selection, grouping, and order. Original
   paths preserve file identity across successive rename and tag proposals.
6. **Apply approved changes.** [src/services/operation-apply.service.ts](src/services/operation-apply.service.ts)
   skips rejected entries, checks path containment and duplicate rename targets,
   and executes operations sequentially through injected adapters. Individual
   failures are collected while remaining operations continue.

The main contracts live in [src/types/library.ts](src/types/library.ts),
[src/types/producer.ts](src/types/producer.ts), and
[src/types/operation.ts](src/types/operation.ts). Library snapshots are persisted;
producer registration and the operation repository are in-memory structures.

## User Workflows

### Command Line

The parser and dispatcher expose the following surface:

| Invocation | Purpose |
| --- | --- |
| No arguments | Open the terminal interface |
| Positional folder path | Open the TUI and auto-scan recognized path forms |
| `scan <folder>` | Scan/cache a library, or reuse a fresh cache |
| `cache list` | List cached roots and counts |
| `cache show <folder>` | Show cached totals and file errors |
| `cache purge [folder]` | Delete one cache, or all caches if omitted |
| `producer create` | Scaffold a producer, with interactive or explicit metadata |
| `producer list` | List registered producer metadata |
| `producer purge <name>` | Attempt to remove a custom producer |
| `-h`, `--help` | Display generated help |
| `-v`, `--version` | Print the version |

There is no literal `version` subcommand and no exposed CLI review/apply command.
The positional TUI shortcut recognizes paths beginning with `/`, `./`, `../`, or
`~`; a bare relative path does not trigger the same auto-scan behavior. See
[src/main.ts](src/main.ts) and [src/presentation/cli.ts](src/presentation/cli.ts).

### Terminal Interface

The normal journey is welcome/cache selection -> scanning -> producer selection
-> operation review -> apply confirmation -> results.

- Welcome supports cached libraries and folder input with suggestions.
- Scanning can be cancelled with Escape; workflow failures generally use toasts.
- Producer selection starts with all producers selected, supports ordering, and
  exposes metadata and configurable arguments through a details modal.
- Review groups proposals by file in a folder tree. Users can accept/reject file
  groups or folders, reorder groups, and inspect before/after values.
- Apply requires confirmation, reports applied/failed counts, and displays up to
  five error messages. The details modal is not an operation editor, despite
  modification support in the underlying state reducer.

Routing and shared state start in
[src/presentation/tui/context/app-provider.tsx](src/presentation/tui/context/app-provider.tsx).
Screen implementations live under [src/presentation/tui/screens/welcome.tsx](src/presentation/tui/screens/welcome.tsx),
[src/presentation/tui/screens/producer-select.tsx](src/presentation/tui/screens/producer-select.tsx),
[src/presentation/tui/screens/review.tsx](src/presentation/tui/screens/review.tsx),
and [src/presentation/tui/screens/apply.tsx](src/presentation/tui/screens/apply.tsx).
Keyboard behavior combines component-level handlers, focus/modal guards, and
shared helpers such as [src/presentation/tui/lib/shortcuts.ts](src/presentation/tui/lib/shortcuts.ts).

## Producers, Configuration, and Safety

The current tree registers six built-ins: title-based renaming, adding/removing
remix suffixes, splitting/combining artist tags, and setting album artist.
Custom producers are `.js`, `.mjs`, or `.ts` ESM modules with a default-exported
producer object. `defineProducer()` provides inferred argument types.

Producers are **trusted local code**, not sandboxed plugins. Importing a module
executes its code before export validation. Readonly TypeScript contracts are
not a security boundary, and returned operations do not receive comprehensive
runtime schema validation.

[src/config.ts](src/config.ts) centralizes configuration:

| Setting | Default |
| --- | --- |
| Library caches | `$XDG_CACHE_HOME/tagwise/libraries`, falling back to `~/.cache/tagwise/libraries` |
| User producers | `$XDG_CONFIG_HOME/tagwise/producers`, falling back to `~/.config/tagwise/producers` |
| `TAGWISE_FILESYSTEM_CONCURRENCY` | 32, maximum 256 |
| `TAGWISE_TAG_WRITE_CONCURRENCY` | 8, maximum 256 |
| `TAGWISE_TAG_WRITE_BATCH_SIZE` | 128, maximum 4096 |

Tag-writing infrastructure supports batching, but the review/apply workflow
submits one tag update at a time. Its effective cross-file write execution is
therefore sequential. Cache freshness uses filesystem mtimes rather than content
hashes; containment checks resolve path strings rather than symlink identities.
See [src/services/filesystem.service.ts](src/services/filesystem.service.ts),
[src/services/tag-writer.service.ts](src/services/tag-writer.service.ts), and
[src/utils/path.ts](src/utils/path.ts).

## Verification and Test Coverage

These non-mutating checks were executed locally against the current checkout:

| Command | Result |
| --- | --- |
| `bun test` | 77 passed, 0 failed, 275 assertions across 16 files |
| `bun run typecheck` | Passed, no TypeScript diagnostics |
| `bun run check` | Passed; 98 files checked, no fixes applied |

Tests cover configuration, path handling, logging, cache serialization,
filesystem freshness, producer loading/scaffolding/arguments, projected pipeline
state, artist-tag producers, review state, apply ordering/validation, TUI helper
functions, and CLI subprocess workflows. Expected error logs in negative apply
tests did not represent test failures.

The explicit `test:unit`, `test:integration`, and `test:e2e` scripts select only
14 files and 67 cases. They omit [tests/folder-suggestion.test.ts](tests/folder-suggestion.test.ts)
and [tests/set-album-artist.test.ts](tests/set-album-artist.test.ts), whose combined
10 cases were included in the successful discovery-based run above.

[.github/workflows/ci.yml](.github/workflows/ci.yml) runs on pull requests with
Bun 1.3.14, frozen-lockfile installation, lint, typecheck, and the scripted test
suites. It does not run compilation or coverage. The pre-commit hook in
[.husky/pre-commit](.husky/pre-commit) runs the Biome check only. Biome's configured
scope is source files, not tests.

No rendered TUI interaction tests or real audio tag-write round trips were found.
CLI scan tests use empty directories, and apply tests inject adapters. Passing
checks therefore do not establish the full interactive scan/review/audio-write
workflow. This exploration did not launch the TUI, compile a distributable,
measure coverage, or test real audio writes or other operating systems.

## Limitations and Suggested Follow-Ups

These are source-level observations and follow-up candidates, not independently
reproduced defects or a formal security audit.

1. **Align the test gate with discovery.** Add the two omitted test files to the
   explicit suites or adopt a discovery strategy that keeps CI comprehensive.
   Otherwise `bun run test` and `bun test` verify different sets of behavior.
2. **Unify producer argument contracts.** Core types and the new album-artist
   producer support `multi-select`, but the custom-module validator and generated
   scaffold declarations omit it. Align
   [src/services/producer-loader.service.ts](src/services/producer-loader.service.ts)
   and [src/services/producer-scaffold.service.ts](src/services/producer-scaffold.service.ts)
   with the shared contract, then cover custom-module loading of that type.
3. **Test dependent proposals after review changes.** Application is best-effort,
   with no rollback or dependency replanning after rejection or reordering.
   Add scenarios involving chained renames and later tag updates. The apply
   workflow also does not explicitly refresh/invalidate the library cache.
4. **Exercise real user-facing boundaries.** Add focused terminal rendering/input
   tests and disposable audio-fixture round trips before relying on helper tests
   as evidence of end-to-end behavior.
5. **Keep producer execution paths explicit.**
   [src/services/producer.service.ts](src/services/producer.service.ts) has a direct
   execution path that adds defaults and attribution but bypasses projected state,
   no-op filtering, and review metadata. Callers needing preview semantics should
   use the pipeline.
6. **Align documentation with runtime acceptance.** [README.md](README.md)
   requires producer title/version and an async function, while the loader permits
   missing title/version and checks function presence rather than async syntax.
   The operation contract also includes `custom`, which preview/application do
   not currently implement. Document supported behavior consistently.

## Contributor Starting Points

- For scan/cache changes, begin with the scanner service and library repository;
  use [tests/library-repository.test.ts](tests/library-repository.test.ts) and
  [tests/filesystem-service.test.ts](tests/filesystem-service.test.ts).
- For producer behavior, begin with the producer contract, pipeline, and built-ins;
  use [tests/producer-pipeline.test.ts](tests/producer-pipeline.test.ts).
- For review/apply behavior, begin with the operation reducer and apply service;
  use [tests/operation-state.test.ts](tests/operation-state.test.ts) and
  [tests/operation-apply.test.ts](tests/operation-apply.test.ts).
- For CLI changes, use the existing Optique parser and
  [tests/cli.integration.test.ts](tests/cli.integration.test.ts).
- Treat [Plan.md](Plan.md) and [MODIFICATIONS.md](MODIFICATIONS.md) as planning
  context, not proof that every listed feature or fix is implemented.

Repository conventions and development commands are documented in
[.github/copilot-instructions.md](.github/copilot-instructions.md). Use Bun for
project commands; the editor's MSBuild task does not match this project's stack.