# TagWise Plugin Protocol

Versioned JSON messages used by [TagWise](https://github.com/aligheisar/tagwise)
and external producer executables. Use this crate when implementing a host or
integrating directly with the wire format.

```toml
[dependencies]
tagwise-plugin-protocol = "0.1.1"
```

A producer reads one JSON request from stdin and writes one JSON response to
stdout. A `describe` request asks for metadata and an argument schema. A
`run` request supplies a library snapshot and arguments and returns proposed
operations and diagnostics. Write logs to stderr.

```json
{"protocol_version":1,"payload":{"type":"describe"}}
```

The crate provides request and response types, encoding and decoding helpers,
message size limits, and argument validation. For Rust producers,
[tagwise-sdk](https://crates.io/crates/tagwise-sdk) handles the stdin and stdout
exchange.

Licensed under MIT.
