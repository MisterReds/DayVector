//! Explicit whole-card choices. A preview pins both sides across UI and worker races.
use super::subtask_update::{apply_server, base, enqueue_with_plan, fields};
use super::{read_plan, ConflictChoice, Store, StoreResult};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Clone, PartialEq)]
pub struct ChildReview {
    id: String,
    parent: String,
    scope: String,
    pub local: Value,
    pub server: Value,
}

pub(super) fn reconsider_old(tx: &Transaction<'_>) -> StoreResult<()> {
    // v14 had no modification bit. Never synthesize a command from a diff.
    let mut q=tx.prepare("SELECT id,parent_id FROM tasks t WHERE parent_id IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM subtask_edits e WHERE e.task_id=t.id)
        AND NOT EXISTS(SELECT 1 FROM subtask_create_intents i LEFT JOIN subtask_create_dispatch d USING(op_id)
          WHERE i.task_id=t.id AND d.request IS NULL)
        AND NOT EXISTS(SELECT 1 FROM local_subtask_before_sync l WHERE l.task_id=t.id
          AND NOT EXISTS(SELECT 1 FROM subtask_create_intents i WHERE i.task_id=t.id))")?;
    let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, parent) = row?;
        if let Ok(Some(b)) = base(tx, &id, &parent) {
            let local = read_plan(tx, &id)?;
            if local.task.title == b.title
                && local.task.body_md == b.body
                && fields(tx, &local, &b.plan)? == b.plan
            {
                continue;
            }
        }
        tx.execute("INSERT OR IGNORE INTO subtask_local_edits VALUES(?)", [id])?;
    }
    Ok(())
}

fn preview(db: &Connection, id: &str) -> StoreResult<Option<ChildReview>> {
    let row: Option<(String, String, String, String)> = db
        .query_row(
            "SELECT c.parent_id,c.snapshot_json,r.scope,v.local_plan FROM subtask_reviews v
         JOIN subtask_plan_checkpoint c USING(task_id) JOIN subtask_plan_receive r ON r.singleton=1
         JOIN tasks t ON t.id=c.task_id AND t.parent_id=c.parent_id WHERE v.task_id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((parent, raw, scope, prior)) = row else {
        return Ok(None);
    };
    let server: Value = serde_json::from_str(&raw)?;
    if server["id"] != id || server["parent_id"] != parent {
        return Err("Связь изменилась.".into());
    }
    let card = read_plan(db, id)?;
    let mut local = fields(db, &card, &serde_json::from_str(&prior)?)?;
    local["title"] = json!(card.task.title);
    local["body_md"] = json!(card.task.body_md);
    Ok(Some(ChildReview {
        id: id.to_owned(),
        parent,
        scope,
        local,
        server,
    }))
}

impl Store {
    pub fn child_review(&self, id: &str) -> StoreResult<Option<ChildReview>> {
        preview(&self.0, id)
    }
    pub fn child_resave_needed(&self, id: &str) -> StoreResult<bool> {
        Ok(self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM subtask_local_edits WHERE task_id=?)",
            [id],
            |r| r.get(0),
        )?)
    }
    pub fn resolve_child(
        &mut self,
        shown: &ChildReview,
        choice: ConflictChoice,
    ) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = &shown.id;
        if preview(&tx, id)?.as_ref() != Some(shown) {
            return Err("Версия изменилась. Открой карточку заново.".into());
        }
        let keep = matches!(choice, ConflictChoice::KeepLocalEdit);
        let archive = json!({"local":shown.local,"server":shown.server}).to_string();
        tx.execute(
            "INSERT INTO subtask_decisions(task_id,keep_local,preview) VALUES(?,?,?)",
            params![id, keep, archive],
        )?;
        let decision = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO subtask_superseded SELECT op_id,?,scope,request FROM subtask_edits
            WHERE task_id=? AND receipt IS NULL",
            params![decision, id],
        )?;
        tx.execute(
            "DELETE FROM subtask_edits WHERE task_id=? AND receipt IS NULL",
            [id],
        )?;
        tx.execute("DELETE FROM subtask_reviews WHERE task_id=?", [id])?;
        tx.execute("DELETE FROM subtask_local_edits WHERE task_id=?", [id])?;
        if keep {
            // Server tombstones cannot be resurrected. Recreate only missing nested rows.
            for (key, table) in [
                ("time_blocks", "time_blocks"),
                ("checklist", "checklist_items"),
            ] {
                for row in shown.local[key].as_array().ok_or("Нет плана.")? {
                    if !shown.server[key]
                        .as_array()
                        .ok_or("Нет версии.")?
                        .iter()
                        .any(|v| v["id"] == row["id"])
                    {
                        tx.execute(
                            &format!("UPDATE {table} SET id=? WHERE task_id=? AND id=?"),
                            params![Uuid::new_v4().to_string(), id, row["id"].as_str()],
                        )?;
                    }
                }
            }
            let local = read_plan(&tx, id)?;
            let plan = fields(&tx, &local, &shown.local)?;
            enqueue_with_plan(&tx, &local, plan)?;
        } else {
            apply_server(&tx, id, &shown.parent, &shown.server)?;
        }
        tx.commit()?;
        Ok(())
    }
}
