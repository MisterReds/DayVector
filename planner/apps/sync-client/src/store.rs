use super::{Commit, Page, Result, SyncHalt, MAX_COMMAND};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Value};
use std::{io, path::Path};
use uuid::Uuid;

const APP_ID: i64 = 0x4456_4331;

pub struct Replica(pub(super) Connection);

pub(super) struct Queued {
    pub op_id: Uuid,
    pub task_id: Uuid,
    pub wire: String,
}

#[derive(Serialize)]
pub struct OutboxItem {
    pub op_id: String,
    pub task_id: String,
    pub state: String,
    pub receipt_cursor: Option<String>,
    pub failure: Option<Value>,
}

fn open_private(path: &Path) -> Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.file_type().is_symlink() {
        return Err("replica database must be a regular file, not a symlink".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return Err("replica database must have private permissions (0600)".into());
        }
    }
    Ok(())
}

impl Replica {
    pub fn open(path: &Path) -> Result<Self> {
        open_private(path)?;
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "trusted_schema", false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let app: i64 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if app == 0 && version == 0 {
            let used: i64 = tx.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )?;
            if used != 0 {
                return Err("refusing to initialize an existing non-replica database".into());
            }
            tx.execute_batch(include_str!("../schema.sql"))?;
            tx.execute(
                "INSERT INTO replica(singleton,device_id) VALUES (1,?)",
                [Uuid::new_v4().to_string()],
            )?;
            tx.pragma_update(None, "application_id", APP_ID)?;
            tx.pragma_update(None, "user_version", 1)?;
        } else if app != APP_ID || version != 1 {
            return Err("not a supported DayVector replica database".into());
        }
        tx.commit()?;
        Ok(Self(db))
    }

    /// The owner calls this once inside its own schema migration transaction.
    /// Do not run it on an existing standalone Replica; that owns its version.
    pub fn initialize_embedded(tx: &rusqlite::Transaction<'_>) -> Result<()> {
        tx.execute_batch(include_str!("../schema.sql"))?;
        tx.execute(
            "INSERT INTO replica(singleton,device_id) VALUES (1,?)",
            [Uuid::new_v4().to_string()],
        )?;
        tx.execute_batch("CREATE TABLE dayvector_embedded_replica (version INTEGER NOT NULL CHECK(version=1)); INSERT INTO dayvector_embedded_replica VALUES (1);")?;
        Ok(())
    }

    /// Opens the owner's database without creating it or changing its version.
    pub fn open_embedded(path: &Path) -> Result<Self> {
        let verify = path.symlink_metadata()?;
        if !verify.is_file() || verify.file_type().is_symlink() {
            return Err("embedded replica must be a regular file".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if verify.permissions().mode() & 0o077 != 0 {
                return Err("embedded replica must have mode 0600".into());
            }
        }
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "trusted_schema", false)?;
        let version: i64 =
            db.query_row("SELECT version FROM dayvector_embedded_replica", [], |r| {
                r.get(0)
            })?;
        if version != 1 {
            return Err("unsupported embedded sync schema".into());
        }
        Ok(Self(db))
    }

    pub fn enqueue(&mut self, action: Value) -> Result<Uuid> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = Self::enqueue_in(&tx, action)?;
        tx.commit()?;
        Ok(id)
    }

    /// Add wire data to the caller's existing transaction. A UI change and
    /// its immutable outbox command either both commit or both roll back.
    pub fn enqueue_in(tx: &rusqlite::Transaction<'_>, action: Value) -> Result<Uuid> {
        let task_id = action_task_id(&action)?;
        let slot: i64 =
            tx.query_row("SELECT COALESCE(MAX(sort_slot),0)+1 FROM outbox", [], |r| {
                r.get(0)
            })?;
        enqueue_at(tx, slot, task_id, action)
    }

    /// A user supplies a deliberate replacement using the current base. The original
    /// request and failure remain visible and the replacement takes its dispatch slot.
    pub fn resolve(&mut self, failed_id: Uuid, action: Value) -> Result<Uuid> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = Self::resolve_in(&tx, failed_id, action)?;
        tx.commit()?;
        Ok(id)
    }

    pub fn resolve_in(
        tx: &rusqlite::Transaction<'_>,
        failed_id: Uuid,
        action: Value,
    ) -> Result<Uuid> {
        let task_id = action_task_id(&action)?;
        let (slot, old_task): (i64, String) = tx.query_row(
            "SELECT sort_slot,task_id FROM outbox WHERE op_id=? AND state IN ('conflict','rejected')",
            [failed_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?.ok_or("only a recorded conflict or rejection can be replaced")?;
        if Uuid::parse_str(&old_task)? != task_id {
            return Err("replacement must address the same task UUID".into());
        }
        tx.execute(
            "UPDATE outbox SET state='superseded' WHERE op_id=?",
            [failed_id.to_string()],
        )?;
        enqueue_at(tx, slot, task_id, action)
    }

    pub fn cards(&self) -> Result<Vec<Value>> {
        let mut q = self
            .0
            .prepare("SELECT snapshot_json FROM cards ORDER BY task_id")?;
        let rows = q.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|v| Ok(serde_json::from_str(&v?)?)).collect()
    }

    pub fn outbox(&self) -> Result<Vec<OutboxItem>> {
        let mut q = self.0.prepare(
            "SELECT op_id,task_id,state,receipt_cursor,failure_json FROM outbox ORDER BY sort_slot,seq",
        )?;
        let mut rows = q.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let failure: Option<String> = row.get(4)?;
            out.push(OutboxItem {
                op_id: row.get(0)?,
                task_id: row.get(1)?,
                state: row.get(2)?,
                receipt_cursor: row.get(3)?,
                failure: failure.as_deref().map(serde_json::from_str).transpose()?,
            });
        }
        Ok(out)
    }

    pub(super) fn pin_generation(&mut self, generation: Uuid) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let known: Option<String> = tx.query_row(
            "SELECT generation FROM replica WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        let actual = generation.to_string();
        match known {
            Some(g) if g != actual => {
                return Err(SyncHalt::HistoryChanged.into());
            }
            Some(_) => {}
            None => {
                tx.execute(
                    "UPDATE replica SET generation=? WHERE singleton=1",
                    [&actual],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn cursor(&self) -> Result<Option<String>> {
        Ok(self
            .0
            .query_row("SELECT cursor FROM replica WHERE singleton=1", [], |r| {
                r.get(0)
            })?)
    }

    // Do not rewrite, discard or send old root operations for nested local cards.
    pub fn check_embedded_legacy(&self) -> Result<()> {
        let local: bool = self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='dayvector_embedded_replica')
                AND EXISTS(SELECT 1 FROM pragma_table_info('tasks') WHERE name='parent_id')",
            [], |r|r.get(0))?;
        if local {
            let conflict: bool = self.0.query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox q JOIN tasks t ON t.id=q.task_id
                                WHERE t.parent_id IS NOT NULL AND q.state<>'superseded')
                     OR EXISTS(SELECT 1 FROM cards c JOIN tasks t ON t.id=c.task_id
                                WHERE t.parent_id IS NOT NULL)",
                [], |r|r.get(0))?;
            if conflict { return Err(super::LegacySubtaskConflict.into()); }
        }
        Ok(())
    }

    pub(super) fn next_pending(&self) -> Result<Option<Queued>> {
        self.check_embedded_legacy()?;
        let row = self
            .0
            .query_row(
                "SELECT q.op_id,q.task_id,q.request_json FROM outbox q WHERE q.state='pending'
             AND NOT EXISTS (
                 SELECT 1 FROM outbox p WHERE p.task_id=q.task_id
                 AND (p.sort_slot < q.sort_slot OR (p.sort_slot=q.sort_slot AND p.seq<q.seq))
                 AND p.state IN ('pending','conflict','rejected')
             )
             ORDER BY q.sort_slot,q.seq LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(op_id, task_id, wire)| {
            let payload: Value = serde_json::from_str(&wire)?;
            let task_id = Uuid::parse_str(&task_id)?;
            let op_id = Uuid::parse_str(&op_id)?;
            if action_task_id(&payload["action"])? != task_id
                || payload["op_id"].as_str() != Some(&op_id.to_string())
            {
                return Err(super::LegacySubtaskConflict.into());
            }
            Ok(Queued { op_id, task_id, wire })
        })
        .transpose()
    }

    pub(super) fn apply_page(
        &mut self,
        generation: Uuid,
        previous: Option<&str>,
        page: &Page,
    ) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (local_gen, current): (String, Option<String>) = tx.query_row(
            "SELECT generation,cursor FROM replica WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if local_gen != generation.to_string() || current.as_deref() != previous {
            return Err("another sync changed this cursor; restart sync".into());
        }
        for commit in &page.items {
            let (task_id, version) = commit.validate()?;
            let op_id = commit.op_id.to_string();
            tx.execute(
                "INSERT INTO observed(op_id,cursor) VALUES (?,?)",
                params![op_id, commit.cursor],
            )?;
            let ack: Option<String> = tx
                .query_row(
                    "SELECT receipt_cursor FROM outbox WHERE op_id=? AND state='acked'",
                    [&op_id],
                    |r| r.get(0),
                )
                .optional()?;
            if ack.as_deref().is_some_and(|cursor| cursor != commit.cursor) {
                return Err("journal/receipt disagreement; page and cursor not applied".into());
            }
            let snapshot = serde_json::to_string(&commit.task)?;
            let changed_rows = tx.execute(
                "INSERT INTO cards(task_id,version,snapshot_json) VALUES (?,?,?)
                 ON CONFLICT(task_id) DO UPDATE SET version=excluded.version,snapshot_json=excluded.snapshot_json
                 WHERE excluded.version >= cards.version",
                params![task_id.to_string(),version,snapshot],
            )?;
            if changed_rows != 1 {
                return Err(
                    "server task revision moved backwards; page and cursor not applied".into(),
                );
            }
            // A pending op is NOT marked applied from the journal alone: its
            // original wire envelope must also match the server-side receipt.
            tx.execute(
                "UPDATE outbox SET state='applied' WHERE op_id=? AND state='acked' AND receipt_cursor=?",
                params![op_id,commit.cursor],
            )?;
        }
        tx.execute(
            "UPDATE replica SET cursor=? WHERE singleton=1",
            [&page.next_cursor],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn accepted(&mut self, commit: &Commit) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let op_id = commit.op_id.to_string();
        let cursor: Option<String> = tx
            .query_row("SELECT cursor FROM observed WHERE op_id=?", [&op_id], |r| {
                r.get(0)
            })
            .optional()?;
        if cursor.as_deref().is_some_and(|v| v != commit.cursor) {
            return Err("receipt did not match previously observed journal".into());
        }
        let state = if cursor.is_some() { "applied" } else { "acked" };
        tx.execute(
            "UPDATE outbox SET state=?, receipt_cursor=? WHERE op_id=? AND state='pending'",
            params![state, commit.cursor, op_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn fail(&mut self, op_id: Uuid, state: &str, failure: Value) -> Result<()> {
        self.0.execute(
            "UPDATE outbox SET state=?, failure_json=? WHERE op_id=? AND state='pending'",
            params![state, serde_json::to_string(&failure)?, op_id.to_string()],
        )?;
        Ok(())
    }
}

fn action_task_id(action: &Value) -> Result<Uuid> {
    let kind = action
        .get("type")
        .and_then(Value::as_str)
        .ok_or("missing action type")?;
    if !matches!(
        kind,
        "create_inbox_task"
            | "patch_task"
            | "set_task_deadline"
            | "put_time_block"
            | "delete_time_block"
            | "put_checklist_item"
            | "delete_checklist_item"
    ) {
        return Err("unsupported command type".into());
    }
    let id = action
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or("missing task UUID")?;
    let id = Uuid::parse_str(id)?;
    if id.is_nil() {
        return Err("empty task UUID".into());
    }
    Ok(id)
}

fn enqueue_at(
    tx: &rusqlite::Transaction<'_>,
    slot: i64,
    task: Uuid,
    action: Value,
) -> Result<Uuid> {
    let op = Uuid::new_v4();
    let device: String =
        tx.query_row("SELECT device_id FROM replica WHERE singleton=1", [], |r| {
            r.get(0)
        })?;
    let wire = json!({ "op_id": op, "device_id": device, "protocol_version": 1, "action": action });
    let wire = serde_json::to_string(&wire)?;
    if wire.len() > MAX_COMMAND {
        return Err("command exceeds 32 KiB".into());
    }
    tx.execute(
        "INSERT INTO outbox(sort_slot,op_id,task_id,request_json,state) VALUES (?,?,?,?,'pending')",
        params![slot, op.to_string(), task.to_string(), wire],
    )?;
    Ok(op)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(task: Uuid, cursor: &str, version: i64, title: &str) -> Commit {
        Commit {
            op_id: Uuid::new_v4(),
            cursor: cursor.to_owned(),
            task: json!({ "id": task, "version": version, "title": title }),
        }
    }

    #[test]
    fn failed_page_keeps_previous_cards_observations_and_cursor() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        let generation = Uuid::new_v4();
        db.execute(
            "INSERT INTO replica(singleton,device_id,generation) VALUES (1,?,?)",
            params![Uuid::new_v4().to_string(), generation.to_string()],
        )
        .unwrap();
        let mut replica = Replica(db);
        let task = Uuid::new_v4();

        let first = Page {
            items: vec![event(task, "one", 2, "подтверждённая карточка")],
            next_cursor: "one".to_owned(),
            has_more: false,
        };
        replica.apply_page(generation, None, &first).unwrap();

        let corrupt_page = Page {
            items: vec![
                event(task, "two", 3, "не должно сохраниться"),
                event(task, "three", 1, "регресс"),
            ],
            next_cursor: "three".to_owned(),
            has_more: false,
        };
        assert!(replica
            .apply_page(generation, Some("one"), &corrupt_page)
            .is_err());
        assert_eq!(replica.cursor().unwrap().as_deref(), Some("one"));
        assert_eq!(replica.cards().unwrap(), vec![first.items[0].task.clone()]);
        let count: i64 = replica
            .0
            .query_row("SELECT count(*) FROM observed", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }
}
