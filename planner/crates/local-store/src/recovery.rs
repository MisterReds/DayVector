use super::{
    read_plan,
    sync::{apply_snapshot, required_text},
    Store, StoreResult,
};
use dayvector_sync_client::{Replica, SyncHalt};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use uuid::Uuid;

pub(super) fn initialize(tx: &Transaction<'_>) -> StoreResult<()> {
    tx.execute_batch(
        "CREATE TABLE sync_recovery (
       singleton INTEGER PRIMARY KEY CHECK(singleton=1),
       reason TEXT CHECK(reason IN ('history_changed','cursor_expired'))
    );
    INSERT INTO sync_recovery VALUES (1,NULL);
    PRAGMA user_version=7;",
    )?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryState {
    HistoryChanged,
    CursorExpired,
}
impl RecoveryState {
    pub fn hint(self) -> &'static str {
        match self {
            Self::HistoryChanged=>"История сервера изменилась. Задачи и очередь остались на телефоне. Восстанови прежнюю историю на сервере и нажми «Повторить без сброса».",
            Self::CursorExpired=>"Сервер больше не принимает этот курсор. Данные не очищены. Восстанови прежний журнал и нажми «Повторить без сброса».",
        }
    }
    fn sql(self) -> &'static str {
        match self {
            Self::HistoryChanged => "history_changed",
            Self::CursorExpired => "cursor_expired",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConflictPreview {
    operation: String,
    task_id: String,
    original: Value,
    server: Value,
    pub server_version: i64,
    pub local_title: String,
    pub local_note: String,
    pub local_done: bool,
    pub server_title: String,
    pub server_note: String,
    pub server_done: bool,
}

#[derive(Clone, Copy)]
pub enum ConflictChoice {
    KeepLocalEdit,
    TakeServer,
}

pub struct ConflictSummary {
    pub editable: Vec<ConflictPreview>,
    pub unsupported: usize,
}

impl Store {
    pub fn record_sync_halt(&self, halt: SyncHalt) -> StoreResult<()> {
        let value = match halt {
            SyncHalt::HistoryChanged => RecoveryState::HistoryChanged,
            SyncHalt::CursorExpired => RecoveryState::CursorExpired,
        };
        self.0.execute(
            "UPDATE sync_recovery SET reason=?1 WHERE singleton=1",
            [value.sql()],
        )?;
        Ok(())
    }

    pub fn clear_sync_halt(&self) -> StoreResult<()> {
        self.0
            .execute("UPDATE sync_recovery SET reason=NULL WHERE singleton=1", [])?;
        Ok(())
    }

    pub fn sync_recovery_state(&self) -> StoreResult<Option<RecoveryState>> {
        let s: Option<String> = self.0.query_row(
            "SELECT reason FROM sync_recovery WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        Ok(s.as_deref().map(|value| match value {
            "history_changed" => RecoveryState::HistoryChanged,
            _ => RecoveryState::CursorExpired,
        }))
    }

    pub fn sync_conflicts(&self) -> StoreResult<ConflictSummary> {
        let mut stmt=self.0.prepare("SELECT op_id FROM outbox WHERE state IN ('conflict','rejected') ORDER BY sort_slot,seq")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut summary = ConflictSummary {
            editable: Vec::new(),
            unsupported: 0,
        };
        for row in rows {
            match conflict(&self.0, &row?)? {
                Some(preview) => summary.editable.push(preview),
                None => summary.unsupported += 1,
            }
        }
        Ok(summary)
    }

    /// Replace only a confirmed, single card revision conflict. Never discard
    /// an operation whose delivery is uncertain or edits to other objects.
    /// The preview is itself a compare-and-swap token of both shown versions.
    pub fn resolve_sync_conflict(
        &mut self,
        shown: &ConflictPreview,
        choice: ConflictChoice,
    ) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let halted: bool = tx.query_row(
            "SELECT reason IS NOT NULL FROM sync_recovery WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        if halted {
            return Err("Сначала восстанови прежнюю историю на сервере.".into());
        }
        let current = conflict(&tx, &shown.operation)?
            .ok_or("Конфликт больше не подходит для этого действия.")?;
        if &current != shown {
            return Err("Карточка снова изменилась. Открой сравнение заново.".into());
        }
        apply_snapshot(&tx, &current.server, current.server_done)?;
        let task = &current.task_id;
        match choice {
            ConflictChoice::KeepLocalEdit => {
                // Replay only fields present in the frozen, confirmed-rejected
                // request, without overriding independent server changes.
                let old = &current.original;
                let mut change = json!({"type":"patch_task","task_id":task,"expected_version":current.server_version});
                let mut title = current.server_title;
                let mut note = current.server_note;
                let mut done = current.server_done;
                if old.get("title").is_some_and(|v| !v.is_null()) {
                    title = current.local_title;
                    change["title"] = json!(title);
                }
                if old.get("body_md").is_some_and(|v| !v.is_null()) {
                    note = current.local_note;
                    change["body_md"] = json!(note);
                }
                if old.get("status").is_some_and(|v| !v.is_null()) {
                    done = current.local_done;
                    change["status"] = json!(if done { "done" } else { "open" });
                }
                let new_revision = current
                    .server_version
                    .checked_add(1)
                    .ok_or("Версия недействительна.")?;
                Replica::resolve_in(&tx, Uuid::parse_str(&shown.operation)?, change)?;
                tx.execute(
                    "UPDATE tasks SET title=?2,body_md=?3,done=?4 WHERE id=?1",
                    params![task, title, note, done],
                )?;
                tx.execute(
                    "UPDATE sync_versions SET version=?2 WHERE kind='task' AND id=?1",
                    params![task, new_revision],
                )?;
            }
            ConflictChoice::TakeServer => {
                if tx.execute(
                    "UPDATE outbox SET state='superseded' WHERE op_id=?1 AND state='conflict'",
                    [&shown.operation],
                )? != 1
                {
                    return Err("Конфликт больше не ожидает решения.".into());
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn conflict(db: &Connection, operation: &str) -> StoreResult<Option<ConflictPreview>> {
    let row=db.query_row("SELECT task_id,request_json,failure_json FROM outbox WHERE op_id=?1 AND state='conflict'",
        [operation],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()?;
    let Some((task_id, raw, Some(failure))) = row else {
        return Ok(None);
    };
    let same_task:i64=db.query_row("SELECT count(*) FROM outbox WHERE task_id=?1 AND state IN ('pending','acked','conflict','rejected')",
        [&task_id],|r|r.get(0))?;
    if same_task != 1 {
        return Ok(None);
    }
    let request: Value = serde_json::from_str(&raw)?;
    let problem: Value = serde_json::from_str(&failure)?;
    let action = request.get("action").cloned().unwrap_or(Value::Null);
    let reported = problem
        .pointer("/details/current")
        .cloned()
        .unwrap_or(Value::Null);
    if action.get("type").and_then(Value::as_str) != Some("patch_task")
        || action.get("task_id").and_then(Value::as_str) != Some(task_id.as_str())
        || problem.get("code").and_then(Value::as_str) != Some("version_conflict")
        || problem
            .pointer("/details/entity_type")
            .and_then(Value::as_str)
            != Some("task")
        || reported.get("id").and_then(Value::as_str) != Some(task_id.as_str())
    {
        return Ok(None);
    }
    let mirror: Option<String> = db
        .query_row(
            "SELECT snapshot_json FROM cards WHERE task_id=?1",
            [&task_id],
            |r| r.get(0),
        )
        .optional()?;
    let reported_v = reported
        .get("version")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .ok_or("Недействительная версия конфликта.")?;
    let server = if let Some(mirror) = mirror {
        let latest: Value = serde_json::from_str(&mirror)?;
        if latest.get("version").and_then(Value::as_i64).unwrap_or(0) >= reported_v {
            latest
        } else {
            reported
        }
    } else {
        reported
    };
    let version = server
        .get("version")
        .and_then(Value::as_i64)
        .ok_or("Нет версии сервера.")?;
    let status = required_text(&server, "status")?;
    if !matches!(status, "open" | "done")
        || server.pointer("/deadline/kind").and_then(Value::as_str) == Some("date")
    {
        return Ok(None);
    }
    let local = read_plan(db, &task_id)?;
    Ok(Some(ConflictPreview {
        operation: operation.into(),
        task_id,
        original: action,
        server_version: version,
        local_title: local.task.title,
        local_note: local.task.body_md,
        local_done: local.task.done,
        server_title: required_text(&server, "title")?.into(),
        server_note: required_text(&server, "body_md")?.into(),
        server_done: status == "done",
        server,
    }))
}
