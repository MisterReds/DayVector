use super::{Store, StoreResult};

use dayvector_sync_client::subtasks::{encode_create, Subtasks};
use planner_domain::Title;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

#[derive(Debug)]
pub(super) struct UnsupportedSubtask;
impl std::fmt::Display for UnsupportedSubtask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Обмен пока не переносит сложные подзадачи; локальная карточка сохранена.")
    }
}
impl std::error::Error for UnsupportedSubtask {}

fn cursor(db: &Connection, api: &Subtasks) -> StoreResult<Option<String>> {
    let sql = if api.is_full() {
        "SELECT scope,cursor FROM subtask_plan_receive WHERE singleton=1"
    } else {
        "SELECT scope,cursor FROM subtask_receive WHERE singleton=1"
    };
    match db.query_row(sql, [],
                        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()? {
        None => Ok(None),
        Some((stored, token)) if stored == api.scope() => Ok(Some(token)),
        _ => Err("История подзадач изменилась; локальные карточки сохранены.".into()),
    }
}

impl Store {
    /// Read a full server snapshot only while the local task still has the exact
    /// received parent relation. Reopening it never overwrites a local edit.
    pub fn received_subtask_snapshot(
        &self,
        task_id: &str,
        parent_id: &str,
    ) -> StoreResult<Option<serde_json::Value>> {
        let raw: Option<String> = self.0.query_row(
            "SELECT c.snapshot_json FROM subtask_plan_checkpoint c
             JOIN tasks t ON t.id=c.task_id AND t.parent_id=c.parent_id
             WHERE c.task_id=?1 AND c.parent_id=?2",
            params![task_id, parent_id],
            |row| row.get(0),
        ).optional()?;
        raw.map(|json| serde_json::from_str(&json).map_err(Into::into)).transpose()
    }

    /// One authenticated create attempt. A failed or lost response leaves the bytes
    /// pinned for the same origin, server generation and device.
    pub fn send_subtask_create(&mut self, api: &Subtasks, op: &str) -> StoreResult<Option<String>> {
        let valid_parent: bool = self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM subtask_create_intents i JOIN tasks c ON c.id=i.task_id
                JOIN tasks p ON p.id=c.parent_id WHERE i.op_id=?1 AND p.parent_id IS NULL)",
            [op], |r|r.get(0))?;
        if !valid_parent { return Err(UnsupportedSubtask.into()); }
        let Some(wire) = self.freeze_subtask_create_snapshot(op, api.scope(), |tx, plan| {
            if api.is_full() {
                let parent = plan.task.parent_id.as_deref().ok_or("У подзадачи нет родителя.")?;
                let fields = super::subtask_update::fields(tx, plan, &serde_json::Value::Null)?;
                return Ok(dayvector_sync_client::subtasks::encode_full_create(
                    op,&plan.task.id,parent,&plan.task.title,&plan.task.body_md,fields)?);
            }
            if plan.task.done || plan.deadline_utc.is_some() || plan.block.is_some() || !plan.checklist.is_empty() {
                return Err(UnsupportedSubtask.into());
            }
            let parent = plan.task.parent_id.as_deref().ok_or("У подзадачи нет родителя.")?;
            encode_create(op, &plan.task.id, parent, &plan.task.title, &plan.task.body_md)
        })? else { return Ok(None); };
        let e = api.create(&wire)?;
        self.complete_subtask_create(op, api.scope(), &wire, &e.cursor)?;
        Ok(Some(e.cursor))
    }

    /// Apply one verified page and its independent cursor in the same transaction.
    /// Missing parents or collisions leave the entire page pending for retry.
    pub fn receive_subtasks(&mut self, api: &Subtasks) -> StoreResult<(usize, bool)> {
        let from = cursor(&self.0, api)?;
        let batch = api.changes(from.as_deref())?;
        let tx = self.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if cursor(&tx, api)? != from {
            return Err("Курсор подзадач изменился; нужен повтор чтения.".into());
        }
        for item in &batch.items {
            let id = item.id.to_string();
            let parent = item.parent_id.to_string();
            let found: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND parent_id IS NULL)",
                [&parent], |r| r.get(0))?;
            if !found { return Err("Сначала синхронизируйте родительскую задачу.".into()); }
            let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
                                            [&id], |r|r.get(0))?;
            if exists {
                // Never replace a legacy projection or offline edit.
                if api.is_full() {
                    let same: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=? AND parent_id=?)",
                        params![id, parent], |r| r.get(0))?;
                    if !same { return Err("Подзадача конфликтует с локальной связью.".into()); }
                    continue;
                }
                // Our acknowledged create is an echo, not a reason to revert a newer edit.
                let ours: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM subtask_create_intents i JOIN subtask_create_dispatch d USING(op_id)
                       JOIN tasks t ON t.id=i.task_id
                       WHERE i.op_id=?1 AND i.task_id=?2 AND d.scope=?3 AND d.receipt=?4 AND t.parent_id=?5)",
                    params![item.op_id.to_string(),id,api.scope(),item.cursor,parent], |r|r.get(0))?;
                if !ours { return Err("Подзадача конфликтует с локальной карточкой.".into()); }
                continue;
            }
            let title = Title::parse(&item.title)?;
            tx.execute("INSERT INTO tasks(id,title,body_md,done,parent_id) VALUES(?1,?2,?3,?4,?5)",
                       params![id,title.as_str(),item.body_md,item.snapshot["status"] == "done",parent])?;
            if api.is_full() {
                super::sync::initial_child_calendar(&tx, &id, &item.snapshot)?;
                tx.execute("INSERT INTO subtask_plan_checkpoint(task_id,parent_id,op_id,cursor,snapshot_json)
                            VALUES(?1,?2,?3,?4,?5)",
                           params![id,parent,item.op_id.to_string(),item.cursor,serde_json::to_string(&item.snapshot)?])?;
            }
        }
        let advance = if api.is_full() {
            "INSERT INTO subtask_plan_receive(singleton,scope,cursor) VALUES(1,?1,?2)
             ON CONFLICT(singleton) DO UPDATE SET cursor=excluded.cursor"
        } else {
            "INSERT INTO subtask_receive(singleton,scope,cursor) VALUES(1,?1,?2)
             ON CONFLICT(singleton) DO UPDATE SET cursor=excluded.cursor"
        };
        tx.execute(advance, params![api.scope(),batch.cursor])?;
        tx.commit()?;
        Ok((batch.items.len(),batch.more))
    }
}
