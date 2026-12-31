# Rust producer SDK

A producer is a standalone executable. Define metadata and implement
`tagwise_sdk::Producer`, then call `tagwise_sdk::serve` from `main`.

Add the SDK to your binary's Cargo manifest. Cargo downloads it from crates.io
and caches it locally.

```toml
[dependencies]
tagwise-sdk = "=0.1.1"
```

To use an unpublished SDK from a local checkout, specify its crate directory.

```toml
[dependencies]
tagwise-sdk = { path = "../tagwise/crates/tagwise-sdk" }
```

Build the [artist tag producer](../examples/artist-tag-producer/src/main.rs)
with `cargo build -p artist-tag-producer`. To inspect its metadata directly,
send a request to the built binary.

```sh
printf '%s' '{"protocol_version":1,"payload":{"type":"describe"}}' |
  target/debug/artist-tag-producer
```

The application-side API is `tagwise_producer_manager::ExecutableProducer`.
Use `load` with the path to the executable, `metadata` to read its argument
schema, and `run` with a registered, synchronized library and a unique batch ID.
`run` returns the pending batch, structured diagnostics, and captured stderr.
The caller registers the producer ID for persistence and uses TagWise's
normal review and execution flow when loading executables directly.

## Manage producers

Press `n` in the Producers screen to create a project in the user plugin
directory, or place a standalone Cargo project there and press `r` to
discover it. Each project needs a `Cargo.toml` and one binary, or a
`package.default-run` when it has multiple binaries. Keep a `Cargo.lock`
with the project to pin dependencies.

### Create a producer in your config directory

From a TagWise checkout, the commands below create a standalone user producer
using the all-fields example. Use a library copy when applying this producer.

```sh
plugin="${TAGWISE_PLUGIN_DIR:-${TAGWISE_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/tagwise}/plugins}/all-fields-producer"
mkdir -p "$plugin/src"
cp -n examples/all-fields-producer/src/main.rs "$plugin/src/main.rs"
```

Create `Cargo.toml` in that producer directory with the following content.
Replace the SDK path with the absolute path to your checkout.

```toml
[package]
name = "all-fields-producer"
version = "0.1.0"
edition = "2024"

[dependencies]
tagwise-sdk = { path = "/absolute/path/to/tagwise/crates/tagwise-sdk" }
```

Run `cargo build --manifest-path "$plugin/Cargo.toml"` to check your code.
Open Producers in TagWise and press `r` to discover the project. TagWise also
builds the project on discovery and rebuilds it after source changes. Select
**Test all text tag fields**, enable it with Space if needed, and press
uppercase `X` to run it by itself. To author a different producer, edit
`src/main.rs` and give it a unique producer ID.

TagWise discovers plugins on startup and when you press `r`. Select a producer
and press Space to toggle it or `a` to edit its arguments. The argument editor
uses the protocol's tagged JSON values, for example
`{"artist":{"type":"string","value":"Example Artist"}}`. Select a plugin
error and use Page Up or Page Down to inspect its diagnostics. Removing a
project directory and refreshing takes it out of the registry. TagWise retains
its saved configuration and operation history.

The user plugin directory defaults to `~/.config/tagwise/plugins/`. TagWise
honors `XDG_CONFIG_HOME` and accepts `TAGWISE_CONFIG_DIR` or
`TAGWISE_PLUGIN_DIR` overrides. Built-in Cargo projects can ship in `plugins/`
next to the TagWise executable or in `../share/tagwise/plugins/` relative to
the executable directory. Add locations with `TAGWISE_BUILTIN_PLUGIN_DIRS`
using the OS path-list separator. A user-installed producer takes precedence
if a built-in reports the same ID.

TagWise stores its SQLite database and compiled executables under
`~/.local/share/tagwise/`, with `XDG_DATA_HOME` and `TAGWISE_DATA_DIR`
overrides. Rust and Cargo must be available to inspect projects and build
them. The build cache uses local sources, manifests, the resolved lockfile,
the compiler, target, and protocol version. Cargo projects and their build
scripts run as trusted local code.

To run a registered producer against an existing synchronized library, use
`tagwise run-producer PRODUCER_ID LIBRARY_ID BATCH_ID`. It uses the saved
arguments and stores a pending batch for review.

## Producer inspector

Declare the inputs your producer consults and the changes it may propose. Use
specific names such as `artist tag`, `relative file path`, and argument names.
Describe tag updates, file renames, and directory moves as distinct changes.

With the current SDK source, set `ProducerMetadata::impact` to a
`ProducerImpact`. Use `ProducerChange::when_enabled(description, argument)`
for a change gated by a Boolean argument. The picker shows the condition and
the configured-step inspector shows its status using the current argument
value or default.

The custom-producer form writes these declarations to
`tagwise-inspector.json` next to `Cargo.toml`. You can edit that file for any
installed producer project that supplies its metadata without `impact`,
including projects using the published SDK. For example:

```json
{
  "uses": ["artist tag", "relative file path", "move_files argument"],
  "changes": [
    {"description": "Update the artist tag"},
    {"description": "Move files into artist folders", "enabled_by": "move_files"}
  ]
}
```

Refresh the producer catalog after editing the file. Tagwise shows the latest
successful run's validated proposal counts for the active library across TUI
sessions. The configured-step inspector prefers the result for that exact step when it
has run in the current session, including pipelines with repeated producers.
For older batches, Tagwise can recover counts from saved proposals.

## Snapshots and proposals

Metadata declares a producer ID, name, title, description, release version,
category tags, and argument definitions. Arguments support booleans, bounded
integers, numbers, strings with optional choices, and multiple string choices. The definition's optional `value`
is its default. The host rejects unknown names, missing required values, and
type or constraint violations before launching a run. The SDK also validates run
arguments when used directly.

A snapshot contains the library ID and name and its non-missing indexed files.
Each file has an opaque ID, library-relative path, and multivalue tags. Use a
file ID for file proposals. A directory move or rename targets a relative
directory path that contains a snapshot file. Producers return operation kinds
and targets. TagWise supplies IDs, expected filesystem state, review and
execution status, and history. It validates proposals through the operation
engine and rejects the entire result if any proposal fails validation. Accepted
operations are revalidated at execution time.

The SDK has no API to modify media, paths, or TagWise's database. Producer
executables are trusted local code and run with the current user's OS permissions.

## Wire contract and compatibility

Each invocation consumes one UTF-8 JSON request on stdin through EOF and
returns one UTF-8 JSON response on stdout through EOF. All messages use the
envelope `{"protocol_version":1,"payload":{...}}`. Requests use types
`describe` and `run`. A run request includes `library` and `arguments`.
Responses use `metadata`, `output`, or `error` with the corresponding
`metadata`, `output`, or `message` field. The protocol crate defines the
complete schema and limits. Use stderr for process logs and
`ProducerOutput.diagnostics` for structured messages.

The host bounds requests at 32 MiB, stdout at 8 MiB, and stderr at 64 KiB.
The default deadline is 30 seconds per invocation and can be overridden by
the host. A timeout, exceeded output limit, nonzero exit, malformed JSON,
or unexpected response fails the call. A producer can return an error message
with a successful process exit by returning `Err(message)` from `run`.

The envelope version identifies the complete wire schema. Hosts require an
exact match and report the supported and received versions when they differ.
Changes incompatible with a strict decoder, including new fields or variants,
require a new protocol version. SDK crate versions govern the Rust source API
and producer release versions identify individual builds. Either can change
independently of the wire version as long as the implementation preserves its
wire contract. A producer built with a matching protocol can run without
recompilation against a host that supports that protocol.

## Built-in producers

The Rust app includes all seven built-ins. It loads external Cargo projects
from the configured plugin directories. The standalone projects under
[plugins](../plugins) remain available for testing and packaging.

| Producer ID | Categories | Behavior and arguments |
| --- | --- | --- |
| `split-artist-tags` | metadata, artist | Splits artist and album artist using the optional `separators` selection (comma, semicolon, ampersand, or slash). Defaults to commas and semicolons in all supported formats. MP3 sorts and deduplicates split values. All formats trim values and discard empty parts. |
| `combine-artist-tags` | metadata, artist | Joins multiple artist or album artist values in FLAC, MP3, M4A, and MP4. The string argument `separator` defaults to comma followed by a space. An empty string joins directly. |
| `set-album-artist` | metadata, artist | Sets `album_artist` to the first artist segment. The `separators` picker defaults to comma and semicolon and also offers ampersand and slash. |
| `remove-remix-tag` | metadata, title | Trims the first title value and removes one exact trailing ` (Remix)` when the remaining title is nonempty. |
| `remix-tag` | metadata, title | Trims the first title value and appends ` (Remix)` when the title is nonempty and lacks that exact suffix. |
| `renamer` | filesystem | Uses the first title value as the new filename stem, preserving the directory and original extension. Skips empty, reserved, and unchanged stems. Removes unsafe filename characters and bounds the complete filename to 255 UTF-8 bytes, including the extension. |
| `organize-by-artist` | filesystem, artist | Proposes moves to `artist/album/filename` or `artist/filename`. Uses the first nonempty album artist for album tracks, falling back to the track artist. A blank album or a `release_type` of `single` puts a track directly under its artist. The boolean `skip_single_track_albums` defaults to true and omits the album folder when the library contains only one track for that artist and album. |

Review groups file moves by destination. Use Space to accept or reset the selected
folder or track, and expand a folder to review its tracks individually. The review
shows the source paths, which destination folders are new, and which moves reuse
paths held by missing index entries. Organize by Artist also places blocked moves
under their intended destinations, lists skipped tracks, and shows the reason for
each placement with its source and destination. The apply confirmation summarizes
selected moves, folders to create, and paths to reuse. Reuse requires an empty destination on disk
and preserves the previous entry’s history. Applying a move
creates its destination folders as needed. Undo removes folders created by file
moves once they are empty. Enable `remove_empty_source_folders` in Organize by Artist to also remove empty source folders after applying moves. This option defaults to off. Rescan existing libraries to index
release type tags added before this producer was available.

Rust uses the common tag key `album_artist`. Splitting a field that contains
only separators or whitespace clears that field. In an `update_tags`
proposal, an empty value array clears the named tag, so one proposal can
clear one artist field and update the other in the same file edit.

To preview several producers, list their IDs in execution order.

```sh
tagwise preview-producers LIBRARY_ID split-artist-tags remix-tag renamer
```

The command prints the projected snapshot as JSON. Each producer sees earlier
tag and path proposals, so running Renamer after Remix Tag uses the updated
title. Ordered preview supports file tag and path changes. It creates no review
batch and writes no media. Use `run-producer` to prepare a review batch for
an individual producer. Destination conflicts and expected file state are
checked through the regular proposal and operation flow.

## Publish the SDK

The SDK depends on two TagWise crates. Package and verify them together with
`cargo publish --locked --dry-run -p tagwise-core -p tagwise-plugin-protocol -p tagwise-sdk`.
The [release workflow](releasing.md) publishes the three crates before the
matching Tagwise binary becomes available on GitHub.


## AI providers in Rust producers

Custom producers can use the workspace's [tagwise-llm](../crates/tagwise-llm)
crate as a Cargo path dependency. Implement the existing `Producer` trait,
and configure either `tagwise_llm::Ollama` with a loopback address or
`tagwise_llm::OpenAi` with an OpenAI-compatible base URL and its API key, if
required. Select a model and use a bounded `Request`. The chosen provider
receives the context included in that request. Validate the structured
response and return existing `ProducerOutput` proposals. The host still
validates those proposals and the user still controls application. Custom
executables supply their own model configuration and must fit within the
host's invocation deadline.
