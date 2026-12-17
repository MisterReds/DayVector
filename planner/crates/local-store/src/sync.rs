use super::{read_plan, read_tasks, Store, StoreResult};
use chrono::{DateTime, SecondsFormat, Utc};
use dayvector_sync_client::Replica;
use planner_domain::TaskPlan;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};

pub(super) fn initialize(tx: &Transaction<'_>) -> StoreResult<()> {
    Replica::initialize_embedded(tx)?;
    tx.execute_batch(
        "CREATE TABLE local_sync (singleton INTEGER PRIMARY KEY CHECK(singleton=1), enabled INTEGER NOT NULL CHECK(enabled IN (0,1)));
         INSERT INTO local_sync VALUES (1,0);
         CREATE TABLE sync_versions (kind TEXT NOT NULL,id TEXT NOT NULL,version INTEGER NOT NULL,PRIMARY KEY(kind,id));
         PRAGMA user_version=6;",
    )?;
    Ok(())
}
pub(super) fn is_enabled(db: &Connection) -> StoreResult<bool> {
    Ok(db.query_row(
        "SELECT enabled FROM local_sync WHERE singleton=1",
        [],
        |r| r.get(0),
    )?)
}

fn next(tx: &Transaction<'_>, kind: &str, id: &str, create: bool) -> StoreResult<Option<i64>> {
    let previous = tx
        .query_row(
            "SELECT version FROM sync_versions WHERE kind=?1 AND id=?2",
            params![kind, id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    match (previous, create) {
        (None, true) => tx.execute(
            "INSERT INTO sync_versions VALUES (?1,?2,1)",
            params![kind, id],
        )?,
        (Some(v), false) => tx.execute(
            "UPDATE sync_versions SET version=?3 WHERE kind=?1 AND id=?2",
            params![kind, id, v.checked_add(1).ok_or("Версия недействительна.")?],
        )?,
        _ => return Err("Локальное состояние и журнал расходятся. Изменение не записано.".into()),
    };
    Ok(previous)
}
pub(super) fn stamp(at: i64) -> StoreResult<String> {
    Ok(DateTime::<Utc>::from_timestamp(at, 0)
        .ok_or("Некорректное время.")?
        .to_rfc3339_opts(SecondsFormat::Secs, true))
}

pub(super) fn queue_changes(
    tx: &Transaction<'_>,
    before: Option<&TaskPlan>,
    after: &TaskPlan,
    old_blocks: &[planner_domain::TimeBlock],
) -> StoreResult<()> {
    if after.task.parent_id.is_some() {
        return Err("Подзадача не поддерживается старым протоколом.".into());
    }
    let id = &after.task.id;
    if before.is_none() {
        next(tx, "task", id, true)?;
        Replica::enqueue_in(
            tx,
            json!({"type":"create_inbox_task","task_id":id,"title":after.task.title,"body_md":after.task.body_md}),
        )?;
    }
    let title_change = before.is_some_and(|b| b.task.title != after.task.title);
    let body_change = before.is_some_and(|b| b.task.body_md != after.task.body_md);
    let completed_change = before.map_or(after.task.done, |b| b.task.done != after.task.done);
    if title_change || body_change || completed_change {
        let version = next(tx, "task", id, false)?;
        let mut action = json!({"type":"patch_task","task_id":id,"expected_version":version});
        if title_change {
            action["title"] = json!(after.task.title);
        }
        if body_change {
            action["body_md"] = json!(after.task.body_md);
        }
        if completed_change {
            action["status"] = json!(if after.task.done { "done" } else { "open" });
        }
        Replica::enqueue_in(tx, action)?;
    }
    if before.and_then(|b| b.deadline_utc) != after.deadline_utc {
        let expected = next(tx, "task", id, false)?;
        let deadline = if let Some(at) = after.deadline_utc {
            json!({"kind":"date_time","at_utc":stamp(at)?,"display_tzid":"Etc/UTC"})
        } else {
            Value::Null
        };
        Replica::enqueue_in(
            tx,
            json!({"type":"set_task_deadline","task_id":id,"expected_version":expected,"deadline":deadline}),
        )?;
    }
    let blocks = super::planning::blocks(tx,id)?;
    if blocks.len() > 16 { return Err("Для обмена доступно до 16 блоков.".into()); }
    for previous in old_blocks {
        if !blocks.iter().any(|v| v.id == previous.id) {
            let expected = next(tx, "block", &previous.id, false)?;
            Replica::enqueue_in(
                tx,
                json!({"type":"delete_time_block","task_id":id,"block_id":previous.id,"expected_version":expected}),
            )?;
        }
    }
    for b in &blocks {
        let old = old_blocks.iter().find(|p| p.id == b.id);
        if old.is_none_or(|p| p.span != b.span) {
            let expected = next(tx, "block", &b.id, old.is_none())?;
            Replica::enqueue_in(
                tx,
                json!({"type":"put_time_block","task_id":id,"block_id":b.id,"expected_version":expected,
              "start_utc":stamp(b.span.start_utc())?,"end_utc":stamp(b.span.end_utc())?,"display_tzid":"Etc/UTC"}),
            )?;
        }
    }
    let old = before.map_or(&[][..], |b| &b.checklist[..]);
    if after.checklist.len() > 48 {
        return Err("В задаче может синхронизироваться не более 48 пунктов.".into());
    }
    for previous in old {
        if !after.checklist.iter().any(|x| x.id == previous.id) {
            let expected = next(tx, "check", &previous.id, false)?;
            Replica::enqueue_in(
                tx,
                json!({"type":"delete_checklist_item","task_id":id,"item_id":previous.id,"expected_version":expected}),
            )?;
        }
    }
    for (pos, item) in after.checklist.iter().enumerate() {
        let prior = old.iter().enumerate().find(|(_, prev)| prev.id == item.id);
        if prior.is_none_or(|(old_pos, old_item)| pos != old_pos || item != old_item) {
            let expected = next(tx, "check", &item.id, prior.is_none())?;
            Replica::enqueue_in(
                tx,
                json!({"type":"put_checklist_item","task_id":id,"item_id":item.id,"expected_version":expected,
              "title":item.title,"done":item.done,"position":pos}),
            )?;
        }
    }
    Ok(())
}

impl Store {
    pub fn enable_sync(&mut self) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !is_enabled(&tx)? {
            // A new destination may receive only cards known to originate here.
            // Anything left by a previous import/projected replica is not proof
            // of local provenance, even when the enabled flag is off.
            let fresh_replica: bool = tx.query_row(
                "SELECT generation IS NULL AND cursor IS NULL
                   AND NOT EXISTS(SELECT 1 FROM cards)
                   AND NOT EXISTS(SELECT 1 FROM observed)
                   AND NOT EXISTS(SELECT 1 FROM outbox)
                   AND NOT EXISTS(SELECT 1 FROM sync_versions)
                   AND NOT EXISTS(SELECT 1 FROM subtask_receive)
                   AND NOT EXISTS(SELECT 1 FROM subtask_plan_receive)
                   AND NOT EXISTS(SELECT 1 FROM subtask_plan_checkpoint)
                   AND NOT EXISTS(SELECT 1 FROM subtask_create_dispatch)
                 FROM replica WHERE singleton=1",
                [],
                |row| row.get(0),
            )?;
            let first_local_children: Vec<String> = if fresh_replica {
                let mut stmt = tx.prepare(
                    "SELECT local.task_id FROM local_subtask_before_sync local
                     JOIN tasks child ON child.id=local.task_id
                     JOIN tasks parent ON parent.id=child.parent_id
                     WHERE parent.parent_id IS NULL
                       AND NOT EXISTS(SELECT 1 FROM subtask_create_intents i WHERE i.task_id=child.id)
                     ORDER BY child.rowid",
                )?;
                let rows = stmt.query_map([], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            } else {
                Vec::new()
            };
            for task in read_tasks(&tx)?.into_iter().filter(|task| task.parent_id.is_none()) {
                queue_changes(&tx, None, &read_plan(&tx, &task.id)?, &[])?;
            }
            for task_id in first_local_children {
                tx.execute(
                    "INSERT INTO subtask_create_intents (op_id,task_id) VALUES (?1,?2)",
                    params![uuid::Uuid::new_v4().to_string(), task_id],
                )?;
            }
            tx.execute("UPDATE local_sync SET enabled=1 WHERE singleton=1", [])?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn queued_sync_operations(&self) -> StoreResult<usize> {
        Ok(self.0.query_row(
            "SELECT count(*) FROM outbox WHERE state IN ('pending','acked','conflict','rejected')",
            [],
            |r| r.get(0),
        )?)
    }
}

impl Store {
    pub fn sync_enabled(&self) -> StoreResult<bool> {
        is_enabled(&self.0)
    }

    /// Only apply snapshots whose local per-task queue has no unconfirmed
    /// operation. Keep local optimistic content on conflict, rejected writes,
    /// and uncertain acknowledgements.
    pub fn project_sync(&mut self) -> StoreResult<(usize, usize)> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let records = {
            let mut q=tx.prepare(
                "SELECT c.snapshot_json FROM cards c WHERE NOT EXISTS (SELECT 1 FROM tasks t WHERE t.id=c.task_id AND t.parent_id IS NOT NULL)
                 AND NOT EXISTS
                 (SELECT 1 FROM outbox q WHERE q.task_id=c.task_id AND q.state IN ('pending','acked','conflict','rejected'))"
            )?;
            let rows = q.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let (mut applied, mut skipped) = (0, 0);
        for row in records {
            let data: Value = serde_json::from_str(&row)?;
            let status = required_text(&data, "status")?;
            if !matches!(status, "open" | "done")
                || data
                    .get("deadline")
                    .and_then(|v| v.get("kind"))
                    .and_then(Value::as_str)
                    == Some("date")
            {
                skipped += 1;
                continue;
            }
            apply_snapshot(&tx, &data, status == "done")?;
            applied += 1;
        }
        tx.commit()?;
        Ok((applied, skipped))
    }
}

pub(super) fn required_text<'a>(row: &'a Value, key: &str) -> StoreResult<&'a str> {
    Ok(row
        .get(key)
        .and_then(Value::as_str)
        .ok_or("Неполная карточка сервера.")?)
}
fn parse_stamp(text: &str) -> StoreResult<i64> {
    let time = DateTime::parse_from_rfc3339(text).map_err(|_| "Недействительное время сервера.")?;
    if time.timestamp_subsec_nanos() != 0 {
        return Err("Ожидалось время с точностью до секунды.".into());
    }
    Ok(time.timestamp())
}
fn copy_version(tx: &Transaction<'_>, kind: &str, id: &str, row: &Value) -> StoreResult<()> {
    let revision = row
        .get("version")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .ok_or("Несовместимая версия объекта.")?;
    tx.execute(
        "INSERT INTO sync_versions VALUES (?1,?2,?3)
      ON CONFLICT(kind,id) DO UPDATE SET version=excluded.version",
        params![kind, id, revision],
    )?;
    Ok(())
}
pub(super) fn apply_snapshot(tx: &Transaction<'_>, data: &Value, done: bool) -> StoreResult<()> {
    let id = required_text(data, "id")?;
    uuid::Uuid::parse_str(id)?;
    let title = planner_domain::Title::parse(required_text(data, "title")?)?;
    let note = required_text(data, "body_md")?;
    if note.len() > 16384 || title.as_str().len() > 512 {
        return Err("Слишком большая карточка сервера.".into());
    }
    let deadline = match data.get("deadline") {
        Some(Value::Null) => None,
        Some(d) if d.get("kind").and_then(Value::as_str) == Some("date_time") => {
            Some(parse_stamp(required_text(d, "at_utc")?)?)
        }
        _ => return Err("Несовместимый срок.".into()),
    };
    tx.execute("INSERT INTO tasks(id,title,body_md,done,deadline_utc) VALUES (?1,?2,?3,?4,?5)
      ON CONFLICT(id) DO UPDATE SET title=excluded.title,body_md=excluded.body_md,done=excluded.done,deadline_utc=excluded.deadline_utc",
        params![id,title.as_str(),note,done,deadline])?;
    copy_version(tx, "task", id, data)?;
    apply_calendar(tx, id, data)
}

// Called only after the task row was inserted by this receive transaction.
// Preserve a floating date in the full snapshot instead of guessing an instant.
pub(super) fn initial_child_calendar(tx: &Transaction<'_>, id: &str, data: &Value) -> StoreResult<()> {
    if data["id"] != id {
        return Err("Подзадача не соответствует снимку.".into());
    }
    if data["deadline"]["kind"] == "date_time" {
        let at = parse_stamp(required_text(&data["deadline"], "at_utc")?)?;
        tx.execute("UPDATE tasks SET deadline_utc=? WHERE id=? AND parent_id IS NOT NULL",
                   params![at,id])?;
    }
    apply_calendar(tx, id, data)
}

fn apply_calendar(tx: &Transaction<'_>, id: &str, data: &Value) -> StoreResult<()> {
    tx.execute("DELETE FROM time_blocks WHERE task_id=?1", [id])?;
    let blocks = data
        .get("time_blocks")
        .and_then(Value::as_array)
        .ok_or("Сервер не прислал расписание.")?;
    if blocks.len() > 16 {
        return Err("Слишком много блоков в карточке.".into());
    }
    for block in blocks {
        let uid = required_text(block, "id")?;
        uuid::Uuid::parse_str(uid)?;
        if required_text(block, "task_id")? != id {
            return Err("Блок принадлежит другой задаче.".into());
        }
        let start = parse_stamp(required_text(block, "start_utc")?)?;
        let end = parse_stamp(required_text(block, "end_utc")?)?;
        tx.execute(
            "INSERT INTO time_blocks VALUES (?1,?2,?3,?4)",
            params![uid, id, start, end],
        )?;
        copy_version(tx, "block", uid, block)?;
    }
    tx.execute("DELETE FROM checklist_items WHERE task_id=?1", [id])?;
    let checklist = data
        .get("checklist")
        .and_then(Value::as_array)
        .ok_or("Сервер не прислал чек-лист.")?;
    if checklist.len() > 48 {
        return Err("Слишком большой чек-лист.".into());
    }
    for (position, item) in checklist.iter().enumerate() {
        let uid = required_text(item, "id")?;
        uuid::Uuid::parse_str(uid)?;
        if required_text(item, "task_id")? != id {
            return Err("Пункт принадлежит другой задаче.".into());
        }
        let title = planner_domain::Title::parse(required_text(item, "title")?)?;
        let done = item
            .get("done")
            .and_then(Value::as_bool)
            .ok_or("Сервер не прислал отметку пункта.")?;
        tx.execute(
            "INSERT INTO checklist_items(id,task_id,title,done,position) VALUES (?1,?2,?3,?4,?5)",
            params![uid, id, title.as_str(), done, position],
        )?;
        copy_version(tx, "check", uid, item)?;
    }
    Ok(())
}
