use super::{subtask_receive::UnsupportedSubtask, Store, StoreResult};
use dayvector_sync_client::{subtasks::Subtasks, sync, Replica, SyncApi, SyncHalt};
use std::path::Path;
use uuid::Uuid;

pub struct SyncSummary {
    pub acknowledged: usize,
    pub received: usize,
    pub pending: usize,
    pub skipped: usize,
    pub conflicts: usize,
    pub subtask_sent: usize,
    pub subtask_received: usize,
    pub subtask_pending: usize,
    pub subtask_supported: bool,
    pub subtask_updates: bool,
    pub subtask_local: usize,
    pub subtask_conflicts: usize,
    pub more: bool,
}

impl Store {
    /// One bounded pass on an I/O worker. Sync and project roots before subtasks.
    pub fn sync_configured(db: &Path, api: &SyncApi) -> StoreResult<SyncSummary> {
        let mut store = Self::open(db)?;
        let mut replica = Replica::open_embedded(db)?;
        let legacy = sync(&mut replica, api)?;
        drop(replica);
        let (_, skipped) = store.project_sync()?;
        store.clear_sync_halt()?;
        let mut out = SyncSummary { acknowledged:legacy.acknowledged, received:legacy.pulled,
            pending:store.queued_sync_operations()?, skipped, conflicts:legacy.conflicts+legacy.rejected,
            subtask_sent:0, subtask_received:0, subtask_pending:store.unsent_subtask_count()?,
            subtask_supported:false, subtask_updates:false, subtask_conflicts:0,
            subtask_local:store.0.query_row("SELECT count(*) FROM subtask_local_edits", [],|r|r.get(0))?, more:legacy.more_pages };
        if legacy.more_pages { return Ok(out); }
        let (device, previous): (String,String) = store.0.query_row(
            "SELECT device_id,generation FROM replica WHERE singleton=1", [], |r|Ok((r.get(0)?,r.get(1)?)))?;
        let basic_api = Subtasks::negotiate(api, Uuid::parse_str(&device)?)?;
        let plan_api = Subtasks::negotiate_full(api, Uuid::parse_str(&device)?)?;
        let Some(receive_api) = plan_api.clone().or_else(|| basic_api.clone()) else {
            return Ok(out);
        };
        let Some(basic_api) = basic_api else { return Ok(out); };
        let generation = Uuid::parse_str(&previous)?;
        if receive_api.generation() != generation || basic_api.generation() != generation {
            return Err(SyncHalt::HistoryChanged.into());
        }
        out.subtask_supported = true;

        // Resolve all frozen requests before asking for events which may echo them.
        let ops = {
            let mut stmt = store.0.prepare(
                "SELECT i.op_id,d.scope FROM subtask_create_intents i JOIN tasks c ON c.id=i.task_id
                     LEFT JOIN tasks p ON p.id=c.parent_id LEFT JOIN subtask_create_dispatch d USING(op_id)
                 WHERE d.receipt IS NULL AND (d.request IS NOT NULL OR (
                     p.id IS NOT NULL AND p.parent_id IS NULL AND (?1 OR (NOT c.done
                     AND c.deadline_utc IS NULL
                     AND NOT EXISTS(SELECT 1 FROM time_blocks b WHERE b.task_id=c.id)
                     AND NOT EXISTS(SELECT 1 FROM checklist_items k WHERE k.task_id=c.id)))))
                 ORDER BY d.request IS NULL,i.rowid LIMIT 8")?;
            let rows = stmt.query_map([plan_api.is_some()], |r|Ok((r.get::<_, String>(0)?,r.get::<_, Option<String>>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (op,scope) in ops {
            let send_api = match scope.as_deref() {
                None => plan_api.as_ref().unwrap_or(&basic_api),
                Some(pinned) if pinned == basic_api.scope() => &basic_api,
                Some(pinned) => match plan_api.as_ref().filter(|a| a.scope() == pinned) {
                    Some(a) => a,
                    // Keep prior bytes intact. Never downgrade a rich request.
                    None => continue,
                },
            };
            match store.send_subtask_create(send_api, &op) {
                Ok(Some(_)) => out.subtask_sent += 1,
                Ok(None) => (),
                Err(err) if err.is::<UnsupportedSubtask>() => (),
                Err(err) => return Err(err),
            }
        }
        let frozen: usize = store.0.query_row(
            "SELECT count(*) FROM subtask_create_dispatch WHERE receipt IS NULL", [], |r|r.get(0))?;
        out.subtask_pending = store.unsent_subtask_count()?;
        if frozen > 0 { out.more = true; return Ok(out); }
        (out.subtask_received,out.more) = store.receive_subtasks(&receive_api)?;
        out.subtask_updates = receive_api.supports_updates();
        if out.subtask_updates && !out.more {
            store.update_children(&receive_api, &mut out)?;
        }
        Ok(out)
    }

    pub(super) fn unsent_subtask_count(&self) -> StoreResult<usize> {
        Ok(self.0.query_row(
            "SELECT (SELECT count(*) FROM subtask_create_intents i LEFT JOIN subtask_create_dispatch d USING(op_id)
             WHERE d.receipt IS NULL) + (SELECT count(*) FROM subtask_edits WHERE receipt IS NULL)", [], |r|r.get(0))?)
    }
}
