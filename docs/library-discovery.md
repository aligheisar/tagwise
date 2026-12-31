# Library registration and discovery

`tagwise_database::LibraryService` registers existing directories using their
canonical UTF-8 paths, caller-provided stable IDs, names, and creation times.
A canonical path can be registered only once. `list`, `get`, `select`, and
`selected` operate on active libraries; selection is persisted in SQLite.
Removal unregisters a library and clears its selection, but retains its files
and history. Registering the same root with its original ID restores it; a
different ID is rejected. Registration and removal do not change music files.

`scan` recursively discovers regular files with case-insensitive MP3, FLAC,
M4A, and MP4 extensions. These are candidates, not a guarantee of valid audio
or metadata support. Results include absolute paths, sizes, and modification
times. The scanner returns per-path I/O errors alongside discoveries; failure
to open or normalize the root is returned as an error. Entries that disappear
or cannot be read produce errors when the operating system reports them.
Directory and file symlinks inside the root are skipped; a symlink supplied as
the root is resolved at registration. Scans are not atomic snapshots and a
concurrently changing tree can affect results.

`record_file` stores a caller-supplied stable ID, relative UTF-8 path, size,
and modification time as signed Unix nanoseconds (stored as decimal text).
`mark_missing` sets the missing flag without deleting the row or its historical
references; recording the same file clears the flag. Callers must never infer
missing files from an incomplete scan.

`synchronize` discovers a registered library and stores snapshots, file
attributes, and SHA-256 content hashes in one SQLite transaction. Existing file
IDs and history survive refreshes and missing files; reappearing paths keep their
IDs. When a discovered file cannot be opened or its metadata cannot be read,
the scan records its error and continues. Failed files appear in the Library
Overview, are excluded from producer inputs, and are retried on the next scan.
Discovery errors that make the inventory incomplete abort the transaction and
emit an `Error` event. `Discovered` and `Reading` events describe progress.
`Finished` means the transaction committed and reports refreshed, unchanged,
newly missing, and failed counts. An event callback should be quick and must not re-enter the
same database connection. A panic or process interruption before commit rolls
back the transaction. SQLite migration 3 adds hashes; older indexed rows gain
hashes and snapshots when next synchronized.

The application uses `synchronize_library` to index tags and embedded artwork
counts. The audio files retain the artwork payloads. The index records file
size, modification time, and a precise filesystem identity when available.
A proposal for a file with a deferred digest verifies that identity before
and after hashing, then caches the SHA-256 digest. The operation engine verifies
the digest before applying an edit. On filesystems without a precise identity,
the scan hashes the file eagerly. SQLite migration 22 removes artwork payloads
from redundant snapshots and reclaims space in large databases.

Unchanged paths reuse cached tags. The compact scan can retain a track's ID
after a same-filesystem rename when it can match a unique file identity.
Eager scans can also match files by unique full content hash. Concurrent
directory or symlink changes may still race traversal.

`indexed_files` returns indexed tags for a single active library, including
missing files. `indexed_file_summaries` also returns the cached artwork count.
Entries without snapshots, such as those created by the older
`record_file` API, are omitted until synchronized. Paths and modification times
must fit the domain's UTF-8 and signed nanosecond representation. Metadata
coverage and unsupported formats are described in [metadata.md](metadata.md).

`validate_target` rejects absolute paths, parent traversal and symlinks in
existing components. This is a preliminary validation, not a race-free write
primitive: filesystem entries can change between validation and use. The future
operation engine must use appropriate race-resistant filesystem operations and
revalidate before changes. Non-UTF-8 roots and stored file paths are rejected;
the scanner itself can report native paths.

The automated end-to-end test uses a temporary music tree and database. To
exercise an existing library read-only, run:

```sh
TAGWISE_E2E_LIBRARY=/path/to/music cargo test -p tagwise-database --test library_e2e real_library_discovery_and_persistence -- --ignored --nocapture
```

The external test stores scan records in a temporary database and does not
write to the library. It requires readable UTF-8 paths, modification times at or
after the Unix epoch, and at least one supported audio candidate.

To index and reopen a real library with the end-to-end test:

```sh
TAGWISE_E2E_LIBRARY=/path/to/music cargo test --release -p tagwise-database --test synchronization_e2e real_library_synchronization -- --ignored --nocapture
```

This test reads the library and stores its index in a temporary directory.
It reports the initial scan time, rescan time, final index size, and the number
of files whose metadata was indexed successfully.
