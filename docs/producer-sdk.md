# Rust producer SDK

A producer is a standalone executable. Define metadata and implement
`tagwise_sdk::Producer`, then call `tagwise_sdk::serve` from `main`.

Add the SDK to your binary's Cargo manifest. For local development, point the
dependency at your TagWise checkout.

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

The application-side API is `tagwise_plugin_manager::ExecutableProducer`.
Use `load` with the path to the executable, `metadata` to read its argument
schema, and `run` with a registered, synchronized library and a unique batch ID.
`run` returns the pending batch, structured diagnostics, and captured stderr.
The caller registers the producer ID for persistence and uses TagWise's
normal review and execution flow. Automatic discovery, builds, and registration
are Phase 10 work.

## Snapshots and proposals

Metadata declares a producer ID, name, title, description, release version,
category tags, and argument definitions. Arguments support booleans, bounded
integers, and strings with optional choices. The definition's optional `value`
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
