# Core domain contracts

`tagwise-core` contains Serde models independent of the UI, database, and metadata implementation. Producers propose operations; these models do not perform filesystem changes. See the [producer SDK guide](producer-sdk.md) for the versioned plugin protocol.

## Identity and serialization

IDs are application-assigned opaque, nonblank strings. IDs must remain stable for the lifetime of the referenced record; allocation and uniqueness across persisted records are responsibilities of the application and database. A batch validates that its operation IDs are unique and that every operation belongs to its library. Producers must have unique argument names.

Serde uses struct field names as written and snake-case enum names. `OperationKind` and `ArgumentKind` use a `type` discriminator; argument values use `type` and `value`. Optional values serialize as `null`. Tags are sorted by field name for deterministic JSON and each field preserves value order. Artwork bytes serialize as an array of integers. Unknown fields are rejected on structs and tagged variants; unknown enum variants are rejected. Deserialization alone does not enforce domain invariants: call `Producer::validate`, `ProducerArgument::validate`, `Operation::validate`, and `OperationBatch::validate` before accepting untrusted data.

Paths are UTF-8 strings. This initial contract cannot represent non-UTF-8 filesystem names. The file modification time is a signed 64-bit count of nanoseconds since the Unix epoch, with a limited representable range (approximately 1677–2262); readers must report out-of-range values rather than truncate. A content hash, when present, is an algorithm-prefixed digest whose computation and verification are deferred to indexing and the operation engine. Neither a hash nor timestamp by itself establishes that an operation is safe.

## Validation and operation safety

Argument validation enforces required values, types, integer bounds and string choices. Operations require nonblank identity and target fields, meaningful tag changes, nonempty artwork, and nonempty distinct destinations. Conflict details are required for conflict execution status and must match the operation's expected state. Review and execution status are separate. Prior tags and backup references are optional because proposals may not have been applied yet.

These checks are structural, not filesystem authorization: a valid operation can still contain an absolute path, traversal, a symlink, a collision, or stale state. The filesystem and operation layers must resolve paths against the registered root, check file and directory semantics, compare expected state immediately before execution, and avoid overwriting existing destinations. Missing files and conflicts must be retained for later history rather than silently discarded.

The SQLite layer uses versioned migrations and enforces persistent identity and referential integrity with database constraints.
