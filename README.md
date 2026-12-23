# Tagwise

Tagwise scans music folders, reviews proposed tag and filename changes, and
applies the changes you approve.

## Requirements

- Bun 1.3 or later

## Install and run

```bash
bun install
bun run start
```

You can also use the CLI directly:

```bash
bun run src/main.ts scan ~/Music
bun run src/main.ts cache list
bun run src/main.ts producer create
```

With no command, Tagwise starts the terminal interface. The TUI lets you scan
or select a cached library, review producers' proposed changes, and choose
which changes to apply.

The built-in **Split Artist Tags** producer splits comma-separated artist and
album artist values into multiple tags for FLAC, MP3, M4A, and MP4 files. For
MP3 files it also splits semicolon-separated values and removes duplicates.
**Combine Artist Tags** joins multiple values into a comma-separated value.
These modes are not always inverses: if a tag value itself contains a comma,
combining it and then splitting can turn that one value into multiple values.

## Rust welcome screen

Run `cargo run -p tagwise-tui --bin tagwise` to open the library picker,
or append `-- ~/Music` to register, select, and scan that folder at startup.
Tagwise remembers the selected library across launches.

| Key | Action |
| --- | --- |
| Tab or a | Enter a library folder path |
| ↑ / ↓ or k / j | Move through registered libraries |
| Tab while typing | Complete the folder path |
| Enter | Scan the typed folder or open the highlighted library |
| Delete | Remove the highlighted library from the picker |
| m | Import Bun library roots and refresh their indexes from disk |
| ? | Show keyboard shortcuts |
| p | Open producer selection |
| Esc | Cancel folder entry, return from producer selection, or exit from the welcome screen |
| q | Exit when no text field is active |

The library overview displays indexed files in a folder tree and flags missing
entries. Move with `↑`/`↓` or `j`/`k`. Use `h`/`l` or `←`/`→` to collapse
and expand folders, or `Enter` to toggle a folder. Select a file to see its
metadata in the inspector. Press `Esc` or `b` to return to the picker.

Press `s` in the overview to scan the active library. The scan screen shows
indexing activity and the result. Press `Esc` during a scan to cancel it.
Press `Enter` or `Esc` after the scan to
return to the refreshed overview.

Press `p` in the overview to open producer selection. Use `↑`/`↓` or
`j`/`k` to browse, `Space` to toggle a producer, and uppercase `J`/`K`
to move it down or up in the run order. Tagwise saves the enabled state
and run order across launches. Use `i` to install a local Cargo project,
`a` or `Enter` to configure the highlighted producer, `Delete` to remove an
installed producer, or `r` to refresh discovery.
Press `Esc` or `b` to go back. The picker reuses the loaded registry within
a session. Press `r` after changing external producer files.

In producer configuration, use `Enter` or `Space` to edit a field and
`←`/`→` to cycle a toggle or choice. Press `d` to restore a field's default
or unset it if it has no default. Confirmed changes save immediately.
Press `Esc` to cancel the current text or choice edit, or to go back.

In Producers, press `x` to run enabled producers in their saved order. Each
producer sees the tags and paths projected by the preceding producers. Use
`X` to run the highlighted producer, including producers that propose
directory changes. **Set Album Artist** takes the first artist using its
selected separator characters, which default to comma and semicolon. Press `v` in the library overview to reopen
prepared batches, and use `[` and `]` to switch between saved proposal batches for that library.
Use `g`/`G` to jump to the first or last item in a list.

Review displays folders, files, and proposals that contribute to an effect.
Press `v` in Review to show all saved proposals, including rejected and
overwritten changes. Select a file to see its accepted effects and the
proposed producer sequence. Select a proposal to inspect its changes and
any recorded or inferred inputs. The built-in Renamer shows the preceding
title proposal when one exists.
Use `h`/`l` to collapse and expand branches. Use `Space` to accept or reset
the selected branch or proposal, `r` to reject it, and `A`/`R` to accept or
reject the selected folder or the focused item’s containing folder. Use `J`/`K` on a file to
reorder it among its siblings. Use `e` on a proposal to edit its destination
or edit tag fields and values individually. A successful edit
returns the proposal to pending for another review. The inspector shows the
proposed changes, with `PgUp`/`PgDn` to scroll. Decisions and edits are saved
as you make them. Audio files are only changed by the apply workflow.

Press `a` in review, then `Enter` to confirm applying the accepted operations.
The apply screen shows recorded progress, conflicts, and failures. Conflicting
files are skipped. When the run finishes, press `Enter` or `Esc` to return to
the refreshed library overview.

Press `H` in the library overview to browse recorded batches for that library.
Press `Enter` to see a batch's operations and their recorded outcomes. In batch
details, press `u` to undo the highlighted operation or `U` to undo the batch's
remaining applied operations. Both actions require confirmation and record a new
batch. Rollback checks for conflicts before changing files.

Press `,` from the library picker or overview to open Settings. Choose Fast or
Verify content scan mode, and turn the workspace inspector on or off. Press
`d` to restore defaults or `Esc` to go back. Changes save immediately.

Rust also discovers Bun producer modules in the Bun configuration directory
when Bun is installed. These modules run with Bun and can propose tag edits
or file renames. The TUI writes its log to
`${XDG_CACHE_HOME:-~/.cache}/tagwise/logs/tagwise.log`.

## Configuration

All settings are optional and can be set as environment variables:

| Variable | Default | Description |
| --- | --- | --- |
| `XDG_CACHE_HOME` | `~/.cache` | Base directory for cached library scans. Tagwise stores its data in `tagwise/libraries` beneath this path. |
| `XDG_CONFIG_HOME` | `~/.config` | Base directory for user configuration. User producers are loaded from `tagwise/producers` beneath this path. |
| `TAGWISE_FILESYSTEM_CONCURRENCY` | `32` | Maximum concurrent file checks in Bun or metadata reads during Rust scans (1–256). |
| `TAGWISE_TAG_WRITE_CONCURRENCY` | `8` | Maximum parallel tag writes within a batch (1–256). Rust runs independent tag writes concurrently. |
| `TAGWISE_TAG_WRITE_BATCH_SIZE` | `128` | Maximum size of a tag write batch (1–4096). |

Cache files are written atomically with owner-only permissions. Remove an
individual cache with `bun run src/main.ts cache purge <folder>`, or clear all
caches with `bun run src/main.ts cache purge`.

## User producers

Add `.js`, `.mjs`, or `.ts` ESM modules to
`$XDG_CONFIG_HOME/tagwise/producers` (default: `~/.config/tagwise/producers`).
Each module must default-export an object with a unique, non-empty `name`, an
async `produce(library, args)` function, a `title`, and a string `version`;
`description` and `args` definitions are optional. Each argument has a unique
`key`, a `title`, a `type` (`string`, `number`, `boolean`, or `select`), and
optional `description` and `required` fields. String and number arguments can
omit a type-appropriate `default`; boolean and select arguments require a
default, and a select default must match one of its option values.
Arguments marked `required` or given a `default` are non-optional in `produce`;
only arguments with neither can be `undefined`. Select arguments also provide
`options` with `label` and `value` strings. The TUI exposes these definitions
as text/number fields, toggles, or choices in the producer details view.
Producers return rename or tag-update operations; they do not apply filesystem
changes directly. Tagwise fills in each operation's `producedBy` field
automatically.

```ts
import { defineProducer } from "../producer-types";

const producer = defineProducer({
  name: "combine-artists",
  title: "Combine Artist Tags",
  version: "1.0.0",
  args: [
    {
      key: "separator",
      title: "Join character",
      description: "Text inserted between artist values.",
      type: "string",
      required: true,
    },
  ],
  async produce(library, args) {
    const separator = args.separator;
    // Use separator when combining values.
    return [];
  },
});

export default producer;
```

`defineProducer` infers the argument keys and value types from `args`, so
`produce` gets autocomplete for configured arguments. Values marked `required`
are validated by Tagwise before the producer runs; a supplied `default` makes
the value available without requiring input.

The `library` passed to a producer is a read-only snapshot of the current fake
library. Producers run in the selected order, and later producers see the
projected results of earlier proposals. User producers are trusted local code
and run in the Tagwise process with its permissions. Invalid modules are
reported and skipped; built-in and other valid producers remain available.

Run `bun run src/main.ts producer create` to scaffold a producer. The CLI asks
for its title, version, and description, creates a uniquely named `.ts` file,
and creates `producer-types.ts` beside the `producers` directory with the full
song-tag, library, and operation contracts. The small producer file imports
those types and provides an editable `produce` loop. Fill in the rules and
return operations to preview.

## Development

```bash
bun run test
bun run test:unit
bun run test:integration
bun run test:e2e
bun run test:coverage
bun run typecheck
bun run check
```

For the Rust metadata adapter, supported audio formats, edit semantics, and fixture tests, see [metadata documentation](docs/metadata.md).

For the Rust producer API, process protocol, and runnable example, see [the producer SDK guide](docs/producer-sdk.md).

## Performance timings

The Rust TUI writes timings to `$XDG_CACHE_HOME/tagwise/logs/tagwise.log`
(default `~/.cache/tagwise/logs/tagwise.log`). CLI commands log to stderr.
Timing records use `duration_ms` and cover library scans, directory discovery,
indexing, producer discovery and execution, proposal validation, batch
persistence, review loading, and applying changes.

Interactive proposal generation uses indexed content hashes and checks file
attributes and paths. Accepting a proposal verifies the file contents, and
applying changes verifies them again. Directory proposals still capture a
complete tree baseline during generation.

To time a fresh Rust index and an unchanged rescan against a real library,
run the existing integration test with a temporary database:

```bash
TAGWISE_E2E_LIBRARY=/path/to/music cargo test -p tagwise-database \
  --test synchronization_e2e real_library_synchronization -- --ignored --nocapture
```
