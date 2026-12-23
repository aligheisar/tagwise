# TagWise Core

Shared Rust types for [TagWise](https://github.com/aligheisar/tagwise), an audio
library and metadata manager. The crate defines indexed files, metadata and
artwork snapshots, producer argument schemas, and operation batches.

```toml
[dependencies]
tagwise-core = "0.1.1"
```

The types support Serde serialization. Validate deserialized values before
persisting or executing them. The application is responsible for filesystem
containment, path collisions, and applying changes.

If you are writing a producer plugin, start with
[tagwise-sdk](https://crates.io/crates/tagwise-sdk).

Licensed under MIT.
