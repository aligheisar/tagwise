# Operation engine

`execute_batch` accepts a prepared batch with at least one accepted operation. Rejected and pending proposals are retained without execution; the batch outcome reflects the accepted operations. It records the batch before executing, marks each accepted operation `applying` before touching the filesystem, validates immediately before mutation, records each result, and continues after ordinary failures and conflicts. A database error or uncertain post-mutation verification stops execution. An `applying` or `uncertain` row requires manual reconciliation because filesystem mutation and SQLite cannot be atomic together; do not retry it without checking the filesystem. Known uncertain outcomes and diagnostics are persisted when SQLite remains writable; if persistence fails, the applying marker remains as a conservative fallback. Index reads for the library are unavailable while a batch is applying, because its cached entries may be stale. The batch guard and index rows are read in one SQLite statement so they use the same database snapshot. Pending operations have not been started by this executor. Only one batch per library may be applying in the same database; an interrupted applying batch must be reconciled before another batch can start. Separate databases and external programs are not covered by this guard. Prepared batches can be loaded with `operation_store::load` and started with `execute_prepared_batch`; applying batches are never resumed automatically. Removing a library with an applying batch is rejected, and an inactive library cannot start a prepared batch.

`propose_indexed_file` constructs pending file proposals from the stored indexed state, so changes after a scan remain detectable. `propose_directory` captures the directory tree state when the proposal is created. Operation paths must use normalized relative components; redundant separators and dot components are rejected. File proposals require a SHA-256 content hash. New directory proposals use a `sha256-tree-v2` snapshot of entry names, types, sizes, and modification times. It rejects nested symlinks and special files without reading track payloads. An edit that preserves size and modification time does not invalidate the snapshot. Saved `sha256-tree-v1` states still verify nested file contents during execution, undo, and reconciliation. Symlink substitutions in source or destination paths are reported as conflicts without following them. Later operations whose paths overlap a failed or conflicting operation, or whose existing files share its Unix device and inode, are recorded as failed, while independent operations continue.

The current Linux implementation supports file and directory renames and moves on the same filesystem using `renameat2` with `RENAME_NOREPLACE`. It rejects cross-filesystem moves with an explicit error and leaves the source in place; it does not fall back to copy-and-delete. Registered roots must remain canonical directories; redirected roots are rejected. On Unix, registration records the root device and inode, which are checked before a batch starts; the opened root is also pinned and checked throughout the batch. Migration records the identity currently present for each available canonical legacy root, so it cannot detect a replacement that happened before migration. A legacy root unavailable at migration has no recorded identity and cannot be used for operations until it is removed and registered again. Directory handles are opened without following symlinks; their locations and source state are checked before and after the rename. Metadata and artwork edits use the metadata adapter to prepare a verified copy, then exchange it with the original. Edits to hard-linked files are reported as conflicts to avoid silently splitting the links; path-only moves remain supported. On Linux, metadata installation copies and verifies ownership, permission bits, and extended attributes visible to the process (including POSIX ACL xattrs). If these cannot be reproduced, the edit is rejected before exchange. When Linux reports inode policy flags, the source and staged file must agree. TagWise rejects immutable and append-only files and does not transfer inode flags. When neither file supports querying flags, TagWise relies on its other attribute checks and the filesystem’s enforcement during exchange. Attributes hidden by filesystem permissions are not covered, and kernel-managed allocation flags are not copied. Before exchange, the engine journals a private `.tagwise-*` staging path and previous tags. While an operation is `applying`, that path may hold either the prepared edit or the displaced original and must be inspected. A normally rejected edit cleans up its unused staging directory. Immediately after a successful exchange, the directory is retained because it holds the displaced original. Staged file contents and directory entries are synchronized before their paths are journaled; directory entries are synchronized after moves and exchanges before results are recorded. The database uses SQLite FULL synchronous mode. A post-mutation sync error stops the batch for reconciliation. These retained originals are not automatically deleted. Direct operations on `.tagwise-*` staging paths are rejected; moving a containing directory updates stored original references in the same transaction as the result. Other platforms return an explicit failure.

Validation and mutation are not atomic against external processes. An open writer or writable mapping may continue writing the displaced original after an exchange; avoid editing files concurrently with other applications. If post-mutation verification finds a changed source, the engine attempts to restore it and records a conflict only after verifying restoration. If it cannot verify restoration, the operation is recorded as uncertain when possible and the batch stops for manual inspection; retained files are not deleted. Successful moves update indexed paths in the same transaction as their result, preserving file identities. Successful metadata edits invalidate the affected cached snapshot and hash; synchronize the library to make the refreshed snapshot available. A move whose destination conflicts with an existing index entry, including a missing file, is rejected before mutation.

A real-file copy test can be run with `TAGWISE_E2E_AUDIO=/path/to/audio cargo test -p tagwise-operations --test execution_e2e real_library_file_copy_conflict_and_metadata_workflow -- --ignored --nocapture`. It copies the supplied file into a temporary library and verifies that the original remains unchanged. The test accepts either a verified metadata update or a recorded preservation error, and always checks an independent rename.

A supplied real MP3 exposed an ID3 URL preservation issue in Lofty’s generic writer. The adapter normalizes URL items in its temporary write representation and verifies the re-read values against the original tag. The real-file copy test now succeeds for a composer edit. On the same file, a title edit is still rejected because a secondary tag also contains that field; this avoids leaving inconsistent values.

Metadata installation checks the open source file's identity, content and attributes immediately before exchange and verifies the displaced and installed files afterward. It does not use file leases or signal handlers. These checks do not guarantee isolation from concurrent external writers. An uncertain result is recorded as uncertain when possible, preserves its journaled staging path, and leaves the batch applying to block further batches for that library until reconciliation. If SQLite cannot record the result, the operation remains applying. Full reconciliation belongs to Phase 8.

Phase 8 is responsible for reconciliation and inspection of interrupted or uncertain operations, backup management and retention, and undo and rollback. Do not delete retained files while their purpose remains unresolved. Producer integration and user-facing workflows belong to later phases. Power-loss durability across all filesystems and coordination across separate databases are outside the Phase 7 contract.

## History, undo, and restart

Use `operation_store::history` to read batch events in order.
`rollback_batch` accepts the original batch ID, an optional operation ID,
and a fresh ID for the undo attempt. A full rollback considers applied
operations in reverse order. A conflict leaves the original operation
applied and blocks dependent operations in the same attempt. Independent
operations can still succeed. Successful undo records a linked history
event and updates the original batch status in the same SQLite transaction
as the inverse result.

Tag rollback uses the recorded prior values. Artwork changes save a
verified original under `~/.local/share/tagwise/backups/` and register its
path and checksum in SQLite before touching the track. Artwork rollback
verifies the copy against the original state before exchange. Keep the
backup directory and SQLite database together when migrating application
data. TagWise retains registered backups and displaced originals for as
long as it retains the corresponding history. An interrupted or uncertain
batch also needs its staging files for reconciliation. The managed artwork
backup supports undo, while the nearby displaced original is evidence of
which side of the filesystem exchange completed. TagWise has no automated
purge. Keep the staging data for unresolved batches and the files referenced
by retained history.

After restart, use `operation_store::interrupted_batches` to identify
batches that require reconciliation. On Linux, `reconcile_batch` verifies
a recorded move or metadata exchange and records the result without
repeating the filesystem mutation. The same procedure covers interrupted
undo batches. It cancels pending operations that never started after
resolving preceding effects. If the evidence is missing or ambiguous,
the batch stays blocked and the retained files are available for manual
inspection. Metadata edits recorded before installed-state checkpoints
were introduced cannot be automatically undone.
