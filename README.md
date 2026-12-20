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
or append `-- ~/Music` to register and select that folder at startup.
Tagwise remembers the selected library across launches.

| Key | Action |
| --- | --- |
| Tab or a | Enter a library folder path |
| ↑ / ↓ or k / j | Move through registered libraries |
| Enter | Open the typed folder or select the highlighted library |
| p | Open plugin management |
| Esc | Cancel folder entry, return from plugins, or exit from the welcome screen |
| q | Exit when no text field is active |

## Configuration

All settings are optional and can be set as environment variables:

| Variable | Default | Description |
| --- | --- | --- |
| `XDG_CACHE_HOME` | `~/.cache` | Base directory for cached library scans. Tagwise stores its data in `tagwise/libraries` beneath this path. |
| `XDG_CONFIG_HOME` | `~/.config` | Base directory for user configuration. User producers are loaded from `tagwise/producers` beneath this path. |
| `TAGWISE_FILESYSTEM_CONCURRENCY` | `32` | Maximum filesystem entries checked concurrently while looking for library changes (1–256). |
| `TAGWISE_TAG_WRITE_CONCURRENCY` | `8` | Maximum parallel tag writes within a batch (1–256). |
| `TAGWISE_TAG_WRITE_BATCH_SIZE` | `128` | Number of tag updates submitted in one batch (1–4096). |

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
