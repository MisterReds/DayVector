//! Durable storage only. A dispatcher must negotiate over authenticated HTTPS before
//! calling this module and validate the response before completing a create.
use super::{Store, StoreResult, read_plan};
use planner_domain::TaskPlan;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

impl Store {
    /// Freeze exactly once, reading the live card under the same write transaction.
    /// Scope is a stable non-secret identifier for server, replica and protocol epoch.
    /// Completed creates return None; retrying a pending create returns the original bytes.
    pub fn freeze_subtask_create(
        &mut self,
        op_id: &str,
        scope: &str,
        encode: impl FnOnce(&TaskPlan) -> StoreResult<Vec<u8>>,
    ) -> StoreResult<Option<Vec<u8>>> {
        self.freeze_subtask_create_snapshot(op_id, scope, |_, plan| encode(plan))
    }

    pub(super) fn freeze_subtask_create_snapshot(
        &mut self, op_id: &str, scope: &str,
        encode: impl FnOnce(&rusqlite::Transaction<'_>, &TaskPlan) -> StoreResult<Vec<u8>>,
    ) -> StoreResult<Option<Vec<u8>>> {
        let tx = self.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx
            .query_row(
                "SELECT scope,request,receipt IS NOT NULL FROM subtask_create_dispatch WHERE op_id=?1",
                [op_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, bool>(2)?)),
            )
            .optional()?;
        if let Some((original, request, complete)) = existing {
            if original != scope {
                return Err("Запрос подзадачи закреплён за другой репликой или сервером.".into());
            }
            return Ok((!complete).then_some(request));
        }
        let id = tx.query_row(
            "SELECT task_id FROM subtask_create_intents WHERE op_id=?1",
            [op_id],
            |r| r.get::<_, String>(0),
        )?;
        let plan = read_plan(&tx, &id)?;
        if plan.task.parent_id.is_none() {
            return Err("У подзадачи больше нет родителя.".into());
        }
        let request = encode(&tx, &plan)?;
        tx.execute(
            "INSERT INTO subtask_create_dispatch(op_id,scope,request) VALUES(?1,?2,?3)",
            params![op_id, scope, &request],
        )?;
        tx.commit()?;
        Ok(Some(request))
    }

    /// Save a verified remote receipt and close the dispatch in one atomic write.
    /// Repetition is idempotent; a different receipt, scope or payload cannot close it.
    /// Local edits after freezing are never changed by this operation.
    pub fn complete_subtask_create(
        &mut self,
        op_id: &str,
        scope: &str,
        request: &[u8],
        receipt: &str,
    ) -> StoreResult<()> {
        let tx = self.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE subtask_create_dispatch SET receipt=?4
              WHERE op_id=?1 AND scope=?2 AND request=?3 AND receipt IS NULL",
            params![op_id, scope, request, receipt],
        )? == 0 {
            let already_recorded: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM subtask_create_dispatch
                  WHERE op_id=?1 AND scope=?2 AND request=?3 AND receipt=?4)",
                params![op_id, scope, request, receipt],
                |r| r.get(0),
            )?;
            if !already_recorded {
                return Err("Квитанция не совпадает с сохранённым запросом.".into());
            }
        }
        tx.commit()?;
        Ok(())
    }
}
