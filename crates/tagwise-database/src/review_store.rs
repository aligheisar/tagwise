//! Immutable review history over the existing prepared operation rows.
use crate::{DatabaseError, Result, operation_store};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use tagwise_core::{BatchStatus, ExecutionStatus, Operation, OperationBatch, ReviewStatus};

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub revision: i64,
    pub generation: i64,
    pub turn: Option<i64>,
}

#[derive(Debug)]
pub struct Revision {
    pub id: i64,
    pub parent: Option<i64>,
    pub source: String,
    pub description: String,
    pub timestamp: String,
    pub turn: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Turn {
    pub id: i64,
    pub instruction: String,
    pub reply: String,
    pub outcome: String,
    pub revision: Option<i64>,
}

pub struct CompletedTurn<'a> {
    pub instruction: &'a str,
    pub reply: &'a str,
    pub outcome: &'a str,
}

#[derive(Serialize, Deserialize)]
struct Delta {
    version: u8,
    changed: Vec<Operation>,
    removed: Vec<String>,
    order: Option<Vec<String>>,
}

impl Delta {
    fn between(before: &[Operation], after: &[Operation]) -> Self {
        let old: HashMap<_, _> = before.iter().map(|op| (&op.id, op)).collect();
        let new: HashSet<_> = after.iter().map(|op| &op.id).collect();
        let removed = before
            .iter()
            .filter(|op| !new.contains(&op.id))
            .map(|op| op.id.clone())
            .collect();
        let changed = after
            .iter()
            .filter(|op| old.get(&op.id).copied() != Some(*op))
            .cloned()
            .collect();
        // Existing rows retain order unless explicitly reordered. New rows append.
        let implicit_order = before
            .iter()
            .filter(|op| new.contains(&op.id))
            .chain(after.iter().filter(|op| !old.contains_key(&op.id)));
        let order = (!implicit_order
            .map(|op| &op.id)
            .eq(after.iter().map(|op| &op.id)))
        .then(|| after.iter().map(|op| op.id.clone()).collect());
        Self {
            version: 1,
            changed,
            removed,
            order,
        }
    }

    fn apply(self, operations: &mut Vec<Operation>) -> Result<()> {
        if self.version != 1 {
            return Err(invalid("unsupported review delta version"));
        }
        let removed: HashSet<_> = self.removed.into_iter().collect();
        operations.retain(|op| !removed.contains(&op.id));
        let positions: HashMap<_, _> = operations
            .iter()
            .enumerate()
            .map(|(i, op)| (op.id.clone(), i))
            .collect();
        for operation in self.changed {
            if let Some(&index) = positions.get(&operation.id) {
                operations[index] = operation;
            } else {
                operations.push(operation);
            }
        }
        if let Some(order) = self.order {
            let mut by_id: HashMap<_, _> = std::mem::take(operations)
                .into_iter()
                .map(|op| (op.id.clone(), op))
                .collect();
            for id in order {
                operations.push(
                    by_id
                        .remove(&id)
                        .ok_or_else(|| invalid("invalid historical proposal order"))?,
                );
            }
            if !by_id.is_empty() {
                return Err(invalid("incomplete historical proposal order"));
            }
        }
        Ok(())
    }
}

fn invalid(message: &str) -> DatabaseError {
    DatabaseError::Invalid(message.into())
}

fn encode(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|error| invalid(&error.to_string()))
}

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS review_sessions (
            batch_id TEXT PRIMARY KEY REFERENCES operation_batches(id) ON DELETE CASCADE,
            active_revision INTEGER NOT NULL, generation INTEGER NOT NULL DEFAULT 0,
            active_turn INTEGER, applied_revision INTEGER
        );
        CREATE TABLE IF NOT EXISTS review_revisions (
            batch_id TEXT NOT NULL REFERENCES review_sessions(batch_id) ON DELETE CASCADE,
            id INTEGER NOT NULL, parent INTEGER, source TEXT NOT NULL, description TEXT NOT NULL,
            timestamp TEXT NOT NULL, turn INTEGER, delta TEXT NOT NULL, PRIMARY KEY(batch_id,id),
            FOREIGN KEY(batch_id,parent) REFERENCES review_revisions(batch_id,id)
        );
        CREATE TABLE IF NOT EXISTS review_turns (
            batch_id TEXT NOT NULL REFERENCES review_sessions(batch_id) ON DELETE CASCADE,
            id INTEGER NOT NULL, parent INTEGER, start_revision INTEGER NOT NULL, result_revision INTEGER,
            instruction TEXT NOT NULL, reply TEXT NOT NULL, outcome TEXT NOT NULL,
            PRIMARY KEY(batch_id,id),
            FOREIGN KEY(batch_id,parent) REFERENCES review_turns(batch_id,id)
        );
        CREATE TABLE IF NOT EXISTS review_positions (
            batch_id TEXT NOT NULL REFERENCES review_sessions(batch_id) ON DELETE CASCADE,
            revision INTEGER NOT NULL, generation INTEGER NOT NULL, turn INTEGER NOT NULL,
            PRIMARY KEY(batch_id,revision,generation)
        );
        CREATE INDEX IF NOT EXISTS review_revision_parent ON review_revisions(batch_id,parent);",
    )?;
    let ids = conn
        .prepare(
            "SELECT id FROM operation_batches WHERE state='prepared'
         AND id NOT IN (SELECT batch_id FROM replaced_root_batches)
         AND id NOT IN (SELECT batch_id FROM review_sessions)",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        let batch =
            operation_store::load(conn, &id)?.ok_or_else(|| invalid("missing prepared batch"))?;
        initialize(conn, &batch, "Review at upgrade")?;
    }
    Ok(())
}

pub(crate) fn initialize(conn: &Connection, batch: &OperationBatch, label: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO review_sessions(batch_id,active_revision) VALUES (?1,0)",
        [&batch.id],
    )?;
    conn.execute(
        &format!("INSERT INTO review_revisions VALUES (?1,0,NULL,'baseline',?2,{NOW},NULL,?3)"),
        params![
            batch.id,
            label,
            encode(&Delta::between(&[], &batch.operations))?
        ],
    )?;
    Ok(())
}

pub fn version(conn: &Connection, batch: &str) -> Result<Version> {
    conn.query_row(
        "SELECT active_revision,generation,active_turn FROM review_sessions WHERE batch_id=?1",
        [batch],
        |row| {
            Ok(Version {
                revision: row.get(0)?,
                generation: row.get(1)?,
                turn: row.get(2)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| invalid("review session is unavailable"))
}

pub fn revisions(conn: &Connection, batch: &str) -> Result<Vec<Revision>> {
    Ok(conn.prepare(
        "SELECT id,parent,source,description,timestamp,turn FROM review_revisions WHERE batch_id=?1 ORDER BY id",
    )?.query_map([batch], |row| Ok(Revision {
        id: row.get(0)?, parent: row.get(1)?, source: row.get(2)?, description: row.get(3)?,
        timestamp: row.get(4)?, turn: row.get(5)?,
    }))?.collect::<rusqlite::Result<_>>()?)
}

pub fn recent_ancestors(
    conn: &Connection,
    batch: &str,
    revision: i64,
) -> Result<Vec<(i64, String)>> {
    Ok(conn
        .prepare(
            "WITH RECURSIVE lineage(id,parent,source,depth) AS (
           SELECT id,parent,source,1 FROM review_revisions WHERE batch_id=?1 AND id=?2
           UNION ALL SELECT r.id,r.parent,r.source,l.depth+1 FROM review_revisions r
           JOIN lineage l ON r.id=l.parent WHERE r.batch_id=?1 AND l.depth<4
         ) SELECT id,source FROM lineage ORDER BY depth",
        )?
        .query_map(params![batch, revision], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn at(conn: &Connection, batch: &str, revision: i64) -> Result<OperationBatch> {
    let (library, current_state): (String, String) = conn.query_row(
        "SELECT library_id,state FROM operation_batches WHERE id=?1",
        [batch],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut statement = conn.prepare_cached(
        "WITH RECURSIVE lineage(id,parent,delta) AS (
            SELECT id,parent,delta FROM review_revisions WHERE batch_id=?1 AND id=?2
            UNION ALL
            SELECT r.id,r.parent,r.delta FROM review_revisions r JOIN lineage l ON r.id=l.parent WHERE r.batch_id=?1
         ) SELECT delta FROM lineage ORDER BY id",
    )?;
    let mut rows = statement.query(params![batch, revision])?;
    let mut operations = Vec::new();
    let mut found = false;
    while let Some(row) = rows.next()? {
        found = true;
        let delta: Delta = serde_json::from_str(&row.get::<_, String>(0)?)
            .map_err(|error| invalid(&error.to_string()))?;
        delta.apply(&mut operations)?;
    }
    if !found {
        return Err(invalid("review revision does not exist"));
    }
    let status = if current_state == "prepared" {
        BatchStatus::Prepared
    } else {
        serde_json::from_value(serde_json::Value::String(current_state))
            .map_err(|error| invalid(&error.to_string()))?
    };
    Ok(OperationBatch {
        id: batch.into(),
        library_id: library,
        status,
        operations,
    })
}

fn check(conn: &Connection, batch: &str, expected: Version) -> Result<()> {
    operation_store::ensure_current_root(conn, batch)?;
    let editable: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_batches b JOIN libraries l ON l.id=b.library_id
         WHERE b.id=?1 AND b.state='prepared' AND l.active=1)",
        [batch],
        |row| row.get(0),
    )?;
    if !editable || version(conn, batch)? != expected {
        return Err(invalid(
            "review changed or is no longer editable; reload review",
        ));
    }
    Ok(())
}

fn next_revision(conn: &Connection, batch: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT max(id)+1 FROM review_revisions WHERE batch_id=?1",
        [batch],
        |row| row.get(0),
    )?)
}

fn write_revision(
    conn: &Connection,
    batch: &str,
    old: Version,
    delta: &Delta,
    source: &str,
    description: &str,
    turn: Option<i64>,
) -> Result<i64> {
    let id = next_revision(conn, batch)?;
    conn.execute(
        &format!("INSERT INTO review_revisions VALUES (?1,?2,?3,?4,?5,{NOW},?6,?7)"),
        params![
            batch,
            id,
            old.revision,
            source,
            description,
            turn,
            encode(delta)?
        ],
    )?;
    Ok(id)
}

fn set_version(conn: &Connection, batch: &str, revision: i64, turn: Option<i64>) -> Result<()> {
    conn.execute("UPDATE review_sessions SET active_revision=?2,active_turn=?3,generation=generation+1 WHERE batch_id=?1", params![batch,revision,turn])?;
    Ok(())
}

/// Record a change already materialized inside the caller's transaction.
pub(crate) fn record_manual(
    conn: &Connection,
    batch: &str,
    before: &[Operation],
    after: &[Operation],
    description: &str,
) -> Result<()> {
    let delta = Delta::between(before, after);
    if delta.changed.is_empty() && delta.removed.is_empty() && delta.order.is_none() {
        return Ok(());
    }
    let old = version(conn, batch)?;
    let revision = write_revision(conn, batch, old, &delta, "manual", description, old.turn)?;
    set_version(conn, batch, revision, old.turn)
}

/// Compare and atomically commit the materialized review, revision and conversation.
pub fn commit(
    conn: &mut Connection,
    before: &OperationBatch,
    expected: Version,
    after: &OperationBatch,
    description: &str,
    turn: Option<CompletedTurn<'_>>,
) -> Result<Version> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(&tx, &before.id, expected)?;
    if operation_store::load(&tx, &before.id)?.as_ref() != Some(before) {
        return Err(invalid("review changed; reload review"));
    }
    let delta = Delta::between(&before.operations, &after.operations);
    let changed = !delta.changed.is_empty() || !delta.removed.is_empty() || delta.order.is_some();
    let turn_id = if let Some(turn) = &turn {
        let result_revision = changed
            .then(|| next_revision(&tx, &before.id))
            .transpose()?;
        Some(tx.query_row(
            "INSERT INTO review_turns SELECT ?1,coalesce(max(id),0)+1,?2,?3,?4,?5,?6,?7
             FROM review_turns WHERE batch_id=?1 RETURNING id",
            params![
                before.id,
                expected.turn,
                expected.revision,
                result_revision,
                turn.instruction,
                turn.reply,
                turn.outcome
            ],
            |row| row.get(0),
        )?)
    } else {
        expected.turn
    };
    if changed {
        materialize(&tx, before, after, false)?;
        let source = if turn.is_some() { "ai" } else { "manual" };
        let revision = write_revision(
            &tx,
            &before.id,
            expected,
            &delta,
            source,
            description,
            turn_id,
        )?;
        set_version(&tx, &before.id, revision, turn_id)?;
    } else if turn.is_some() {
        set_version(&tx, &before.id, expected.revision, turn_id)?;
    }
    let saved = version(&tx, &before.id)?;
    tx.commit()?;
    Ok(saved)
}

pub fn activate(
    conn: &mut Connection,
    batch: &str,
    expected: Version,
    target: i64,
    resume_conversation: bool,
) -> Result<OperationBatch> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(&tx, batch, expected)?;
    let before =
        operation_store::load(&tx, batch)?.ok_or_else(|| invalid("missing review batch"))?;
    let after = at(&tx, batch, target)?;
    save_conversation_position(&tx, batch, expected)?;
    let checkpoint = || {
        tx.query_row(
            "SELECT turn FROM review_revisions WHERE batch_id=?1 AND id=?2",
            params![batch, target],
            |row| row.get::<_, Option<i64>>(0),
        )
    };
    let position = if resume_conversation {
        tx.query_row(
            "SELECT turn FROM review_positions WHERE batch_id=?1 AND revision=?2 ORDER BY generation DESC LIMIT 1",
            params![batch, target],
            |row| row.get::<_, Option<i64>>(0),
        ).optional()?
    } else {
        None
    };
    let turn = match position {
        Some(cursor) => cursor,
        None => checkpoint()?,
    };
    materialize(&tx, &before, &after, true)?;
    set_version(&tx, batch, target, turn)?;
    tx.commit()?;
    Ok(after)
}

/// Start a fresh conversation at the current review revision.
pub fn clear_conversation(
    conn: &mut Connection,
    batch: &str,
    expected: Version,
) -> Result<Version> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(&tx, batch, expected)?;
    save_conversation_position(&tx, batch, expected)?;
    set_version(&tx, batch, expected.revision, None)?;
    let saved = version(&tx, batch)?;
    tx.commit()?;
    Ok(saved)
}

fn save_conversation_position(conn: &Connection, batch: &str, expected: Version) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO review_positions VALUES (?1,?2,?3,?4)",
        params![batch, expected.revision, expected.generation, expected.turn],
    )?;
    Ok(())
}

/// Recover the origin of proposals created before AI had its own producer ID.
pub fn legacy_ai_proposals(conn: &Connection, batch: &str) -> Result<HashSet<String>> {
    Ok(conn
        .prepare(
            "WITH origins AS (
             SELECT json_extract(op.value, '$.id') AS id, min(r.id) AS revision
             FROM review_revisions r, json_each(r.delta, '$.changed') op
             WHERE r.batch_id=?1 AND json_extract(op.value, '$.producer_id')=?2
             GROUP BY json_extract(op.value, '$.id')
         )
         SELECT origins.id FROM origins JOIN review_revisions r
         ON r.batch_id=?1 AND r.id=origins.revision WHERE r.source='ai'",
        )?
        .query_map(
            params![batch, operation_store::MANUAL_REVIEW_PRODUCER],
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn conversation(
    conn: &Connection,
    batch: &str,
    cursor: Option<i64>,
    limit: usize,
) -> Result<Vec<Turn>> {
    let mut turns = conn.prepare(
        "WITH RECURSIVE thread(id,parent,instruction,reply,outcome,result_revision,depth) AS (
          SELECT id,parent,instruction,reply,outcome,result_revision,1 FROM review_turns WHERE batch_id=?1 AND id=?2
          UNION ALL SELECT t.id,t.parent,t.instruction,t.reply,t.outcome,t.result_revision,thread.depth+1
          FROM review_turns t JOIN thread ON t.id=thread.parent WHERE t.batch_id=?1 AND thread.depth<?3
        ) SELECT id,instruction,reply,outcome,result_revision FROM thread ORDER BY depth DESC",
    )?.query_map(params![batch,cursor,limit.clamp(1,100)], |row| Ok(Turn {
        id: row.get(0)?, instruction: row.get(1)?, reply: row.get(2)?, outcome: row.get(3)?, revision: row.get(4)?,
    }))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if limit == 0 {
        turns.clear();
    }
    Ok(turns)
}

fn materialize(
    conn: &Connection,
    before: &OperationBatch,
    after: &OperationBatch,
    restoring: bool,
) -> Result<()> {
    if before.id != after.id
        || before.library_id != after.library_id
        || after.status != BatchStatus::Prepared
    {
        return Err(invalid("review cannot change batch identity"));
    }
    after.validate().map_err(invalid)?;
    let original: HashMap<_, _> = before.operations.iter().map(|op| (&op.id, op)).collect();
    let proposed: HashMap<_, _> = after.operations.iter().map(|op| (&op.id, op)).collect();
    for op in &before.operations {
        match proposed.get(&op.id) {
            Some(updated) if op != *updated => {
                let mut expected = op.clone();
                expected.kind.clone_from(&updated.kind);
                expected.review.clone_from(&updated.review);
                if &expected != *updated {
                    return Err(invalid("review cannot change proposal identity or expected state"));
                }
                operation_store::save_review_row(conn, &before.id, op, updated.kind.clone(), updated.review.clone())?;
            }
            None if !operation_store::is_review_producer(&op.producer_id)
                || conn.execute("DELETE FROM operations WHERE id=?1 AND batch_id=?2 AND producer_id IS NULL AND execution_status='pending'
                   AND NOT EXISTS(SELECT 1 FROM operation_undos WHERE inverse_id=?1)", params![op.id,before.id])? != 1 => {
                return Err(invalid("review can only remove proposals added during review"));
            }
            _ => {}
        }
    }
    for op in after
        .operations
        .iter()
        .filter(|op| !original.contains_key(&op.id))
    {
        if !operation_store::is_review_producer(&op.producer_id)
            || op.execution != ExecutionStatus::Pending
            || op.previous_tags.is_some()
            || op.backup_reference.is_some()
            || op.conflict.is_some()
            || !matches!(
                op.kind,
                tagwise_core::OperationKind::UpdateTags { .. }
                    | tagwise_core::OperationKind::MoveFile { .. }
            )
        {
            return Err(invalid("review can only add pending file proposals"));
        }
        if conn.execute(
            "INSERT INTO operations(id,batch_id,file_id,operation_json,review_status,execution_status)
             SELECT ?1,?2,f.id,?3,?4,'pending' FROM files f WHERE f.id=?5 AND f.library_id=?6
             AND (?7 OR (f.path=?8 AND f.missing=0))",
            params![op.id,after.id,encode(op)?,review_name(&op.review),op.file_id,after.library_id,restoring,op.target],
        )? != 1 {
            return Err(invalid("review file is unavailable"));
        }
    }
    let order = before
        .operations
        .iter()
        .filter(|op| proposed.contains_key(&op.id))
        .chain(
            after
                .operations
                .iter()
                .filter(|op| !original.contains_key(&op.id)),
        );
    if !order
        .map(|op| &op.id)
        .eq(after.operations.iter().map(|op| &op.id))
    {
        operation_store::move_review_operations_to_end(conn, &before.id, after.operations.iter())?;
    }
    Ok(())
}

fn review_name(review: &ReviewStatus) -> &'static str {
    match review {
        ReviewStatus::Pending => "pending",
        ReviewStatus::Accepted => "accepted",
        ReviewStatus::Rejected => "rejected",
    }
}
