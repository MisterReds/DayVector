use super::{Store, StoreResult};
use rusqlite::OptionalExtension;
use std::collections::HashSet;

impl Store {
    pub fn move_draft_to_copy(&self, slot: &str) -> StoreResult<()> {
        self.0.execute(
            "UPDATE editor_drafts SET slot=?1 WHERE slot=?2",
            [&format!("copy:{}", uuid::Uuid::new_v4()), slot],
        )?;
        Ok(())
    }
    pub fn put_draft(&self, slot: &str, payload: &str) -> StoreResult<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO editor_drafts(slot,payload) VALUES(?1,?2)",
            [slot, payload],
        )?;
        Ok(())
    }

    pub fn draft(&self, slot: &str) -> StoreResult<Option<String>> {
        Ok(self
            .0
            .query_row(
                "SELECT payload FROM editor_drafts WHERE slot=?1",
                [slot],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn drafts(&self) -> StoreResult<Vec<(String, String)>> {
        let mut query = self
            .0
            .prepare("SELECT slot,payload FROM editor_drafts ORDER BY rowid DESC")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn discard_draft(&self, slot: &str) -> StoreResult<()> {
        self.0
            .execute("DELETE FROM editor_drafts WHERE slot=?1", [slot])?;
        Ok(())
    }

    pub fn trash_local(&self, id: &str) -> StoreResult<()> {
        self.0
            .execute("INSERT INTO local_trash(task_id) VALUES(?1)", [id])?;
        Ok(())
    }

    pub fn restore_local(&self, id: &str) -> StoreResult<()> {
        self.0
            .execute("DELETE FROM local_trash WHERE task_id=?1", [id])?;
        Ok(())
    }

    pub fn hidden_tasks(&self) -> StoreResult<HashSet<String>> {
        let mut query = self.0.prepare("SELECT id FROM hidden_tasks")?;
        let rows = query.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn trash_entries(&self) -> StoreResult<Vec<(String, String)>> {
        let mut query = self.0.prepare(
            "SELECT t.id,t.title FROM local_trash l JOIN tasks t ON t.id=l.task_id
             WHERE t.parent_id IS NULL OR t.parent_id NOT IN (SELECT id FROM hidden_tasks)
             ORDER BY l.rowid DESC",
        )?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

impl Store {
    /// Only change completion. Leave concurrent text, schedule and checklist edits intact.
    pub fn set_completed(&mut self, id: &str, done: bool) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let old = super::read_plan(&tx, id)?;
        if old.task.done != done {
            tx.execute(
                "UPDATE tasks SET done=? WHERE id=?",
                rusqlite::params![done, id],
            )?;
            if super::sync::is_enabled(&tx)? {
                let saved = super::read_plan(&tx, id)?;
                if old.task.parent_id.is_some() {
                    super::subtask_update::enqueue(&tx, &saved)?;
                } else {
                    let blocks = super::planning::blocks(&tx, id)?;
                    super::sync::queue_changes(&tx, Some(&old), &saved, &blocks)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}
