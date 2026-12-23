# TagWise Producer SDK

Build standalone Rust producer plugins for
[TagWise](https://github.com/aligheisar/tagwise). A producer reads an indexed
library snapshot and proposes changes for users to review in TagWise.

Add the SDK to a Rust binary crate:

```toml
[dependencies]
tagwise-sdk = "0.1.1"
```

Implement the `Producer` trait:

- `metadata` declares a unique ID, title, version, and optional arguments.
- `run` receives the library snapshot and validated arguments and returns
  a `ProducerOutput` with proposals and diagnostics.

Call `tagwise_sdk::serve` from `main` to handle requests over stdin and stdout.
Write logs to stderr. See the [artist tag producer example](https://github.com/aligheisar/tagwise/blob/HEAD/examples/artist-tag-producer/src/main.rs)
for a complete implementation.

In the TagWise Producers screen, press `n` to create a starter project in the
user plugin directory. Cargo downloads and caches the SDK,
so a TagWise source checkout is optional. Keep the project's `Cargo.lock`
with its source.

Licensed under MIT.
