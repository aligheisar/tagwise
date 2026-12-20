# Phase 8 implementation plan

## Gate and scope

Follow `ARCHITECTURE.md` and the Phase 8 acceptance criteria in `ROADMAP.md`. Phase 7 has since been merged at commit `15f55c0`: the operation engine is no longer a scaffold and provides persisted batch execution and conflict handling. Audit the current indexing and operation engine and its tests for unresolved correctness or data-safety failures before building on it. Interrupted or uncertain execution explicitly requires the reconciliation introduced in this phase; do not treat it as already implemented. Do not silently expand scope into earlier phases.

## Implementation sequence once the gate is met

1. Audit the existing operation engine, database migrations, metadata capabilities, filesystem safeguards and tests. Map each operation variant to its inverse and identify dependencies between operations, paths and batches. Resolve any architecture conflicts before coding.
2. Add versioned migrations and repository APIs for batches, ordered operation history, before and verified after state, rollback events, backup references and integrity data. Preserve existing databases and distinguish review, execution, rollback and recovery states. Model the architecture's batch states and durable in-progress checkpoints. Record failures and conflicts without reporting success prematurely.
3. Implement a backup manager under the architecture's data directory with unique batch directories. Create durable, verified copies before destructive writes, record integrity and ownership, and fail closed on backup or database errors. Ensure paths and cleanup cannot escape managed storage. Retain every backup referenced by retained history; document explicit cleanup and orphan handling.
4. Integrate history and backup preparation into the centralized engine before filesystem mutation. Capture prior metadata for ordinary tag changes and verified physical backups when necessary, particularly artwork. Persist intent before mutation and record verified resulting state after it; explicitly account for crashes between filesystem and database updates.
5. Implement individual undo through the operation engine. Validate library membership, current post-apply identity and content, destination collisions and backup integrity immediately before restoration. Restore prior metadata or verified backup, or reverse path operations safely. Record undo as a new linked history event and verify its effect before marking it successful. Never overwrite unexpected external changes.
6. Implement batch rollback in reverse dependency/order, continuing only for independent operations after conflicts or failures. Persist per-operation outcomes and derive accurate batch status. Handle repeated undo and rollback requests safely and explicitly.
7. Implement restart reconciliation for interrupted apply and rollback. Compare durable intent, pre-state, post-state and actual filesystem state; finalize only when evidence proves the effect, otherwise preserve backups and report an unresolved conflict requiring intervention. Make recovery idempotent and avoid repeating destructive actions blindly.
8. Document APIs, state transitions, backup layout, retention, recovery limitations and operator guidance. Keep UI and producer work in their later phases.

## Verification

- Test migrations from existing databases, persistence across reopen, transaction failures, event ordering and batch state transitions.
- Use real metadata fixtures to verify tag restoration, preservation of unrelated values and artwork backup restoration; reject missing or corrupted backups.
- Exercise all supported file and directory operations, multiple operations on the same target, reverse-order rollback, collisions, changed or missing files, out-of-root paths, symlinks, partial failures and independent continuation.
- Inject interruption at each durable checkpoint around backup creation, filesystem mutation and database commit for apply and rollback; reopen and reconcile repeatedly, confirming no false success or loss of recoverable data.
- Verify retention never deletes referenced backups, including interrupted and partially reverted batches.
- Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`, plus relevant integration checks. Review the diff for data-loss paths and report limitations and prerequisites for Phase 9.
