//! The only write boundary for confirmed assistant proposals.
use super::*;
use planner_domain::{PlanChange, Title};
use std::collections::HashSet;

const STALE: &str = "Задача или расписание изменились. Запроси новый план.";
const CLASH: &str = "Время занято. Сними пересекающиеся пункты или запроси другой план.";

/// Only public fields of a selectable task. Notes, checklists and other task
/// contents do not belong to this projection. Never cache it across sends.
#[derive(Debug)]
pub struct ChatTask {
    pub id: String,
    pub title: String,
    pub done: bool,
    pub deadline: Option<i64>,
    pub blocks: Vec<TimeBlock>,
}

impl Store {
    /// The composer only needs visibility. Do not hydrate every note or task to open chat.
    pub fn has_chat_context(&self, days: &[TimeSpan]) -> StoreResult<bool> {
        let base: bool = self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge WHERE allowed AND NOT archived)
             OR EXISTS(SELECT 1 FROM tasks WHERE NOT done AND id NOT IN
                (SELECT id FROM hidden_tasks))",
            [],
            |row| row.get(0),
        )?;
        if base {
            return Ok(true);
        }
        let mut query = self.0.prepare(
            "SELECT EXISTS(SELECT 1 FROM time_blocks WHERE start_utc < ?2 AND end_utc > ?1
             AND task_id NOT IN (SELECT id FROM hidden_tasks))",
        )?;
        for day in days {
            if query.query_row([day.start_utc(), day.end_utc()], |row| {
                row.get::<_, bool>(0)
            })? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// One read snapshot ordered like planning::blocks, including tasks outside
    /// the current week. A completed task is only shown inside a day summary.
    pub fn chat_tasks(&self) -> StoreResult<Vec<ChatTask>> {
        let mut q = self.0.prepare(
            "SELECT t.id, t.title, t.done, t.deadline_utc, b.id, b.start_utc, b.end_utc
             FROM tasks t LEFT JOIN time_blocks b ON b.task_id=t.id
             WHERE t.id NOT IN (SELECT id FROM hidden_tasks) AND (NOT t.done OR b.id IS NOT NULL)
             ORDER BY t.rowid DESC, b.rowid",
        )?;
        let mut rows = q.query([])?;
        let mut tasks = Vec::<ChatTask>::new();
        while let Some(row) = rows.next()? {
            let id = row.get::<_, String>(0)?;
            if tasks.last().is_none_or(|t| t.id != id) {
                tasks.push(ChatTask {
                    id: id.clone(),
                    title: row.get(1)?,
                    done: row.get(2)?,
                    deadline: row.get(3)?,
                    blocks: Vec::new(),
                });
            }
            if let Some(block) = row.get::<_, Option<String>>(4)? {
                tasks.last_mut().ok_or(STALE)?.blocks.push(TimeBlock {
                    id: block,
                    task_id: id,
                    span: TimeSpan::new(row.get(5)?, row.get(6)?)?,
                });
            }
        }
        Ok(tasks)
    }

    pub fn unplanned_ids(&self) -> StoreResult<HashSet<String>> {
        let mut rows = self.0.prepare(
            "SELECT id FROM tasks WHERE NOT done AND id NOT IN
           (SELECT id FROM hidden_tasks) AND id NOT IN (SELECT task_id FROM time_blocks)",
        )?;
        let ids = rows.query_map([], |row| row.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }
    pub fn confirm_plan(
        &mut self,
        receipt: Uuid,
        changes: &[PlanChange],
        now: i64,
    ) -> StoreResult<()> {
        if changes.is_empty() || changes.len() > 16 {
            return Err("Выбери от 1 до 16 изменений.".into());
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Keep v19 readable by older releases. No task text is stored in receipts.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS assistant_receipts(id TEXT PRIMARY KEY) STRICT;",
        )?;
        if tx.execute(
            "INSERT OR IGNORE INTO assistant_receipts(id) VALUES(?)",
            [receipt.to_string()],
        )? != 1
        {
            return Err("План уже применён.".into());
        }
        let mut moving = HashSet::new();
        let mut assigned = HashSet::new();
        let mut titles = HashSet::new();
        if changes
            .iter()
            .any(|c| matches!(c, PlanChange::Create { .. }))
        {
            let mut existing=tx.prepare("SELECT title FROM tasks WHERE NOT done AND id NOT IN (SELECT id FROM hidden_tasks)")?;
            for name in existing.query_map([], |r| r.get::<_, String>(0))? {
                titles.insert(name?.trim().to_lowercase());
            }
        }
        let mut spans: Vec<TimeSpan> = Vec::new();
        for change in changes {
            if let Some(span) = change.span() {
                if span.start_utc() < now || span.end_utc().saturating_sub(span.start_utc()) > 86400
                {
                    return Err(
                        "Проверь время. Блок должен быть в будущем и не длиннее суток.".into(),
                    );
                }
                if spans
                    .iter()
                    .any(|b| b.start_utc() < span.end_utc() && b.end_utc() > span.start_utc())
                {
                    return Err(CLASH.into());
                }
                spans.push(span);
            }
            match change {
                PlanChange::Create { title, .. } => {
                    Title::parse(title)?;
                    let normalized = title.trim().to_lowercase();
                    if !titles.insert(normalized) {
                        return Err("Такая задача уже есть. Сними дубликат или предложи перенести существующую.".into());
                    }
                }
                PlanChange::Schedule { target, span } => {
                    let id = &target.task_id;
                    let old = read_plan(&tx, id)?;
                    if old.task.done
                        || old.task.title != target.title
                        || planning::blocks(&tx, id)?.as_slice() != target.blocks.as_ref()
                        || tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM hidden_tasks WHERE id=?)",
                            [id],
                            |r| r.get::<_, bool>(0),
                        )?
                    {
                        return Err(STALE.into());
                    }
                    if let Some(key) = &target.block_id {
                        let prev = target.blocks.iter().find(|b| &b.id == key).ok_or(STALE)?;
                        if !moving.insert(key.clone()) || prev.span == *span {
                            return Err("Повторный перенос блока.".into());
                        }
                    } else if !target.blocks.is_empty() || !assigned.insert(id.clone()) {
                        return Err(STALE.into());
                    }
                }
            }
        }
        // Only selected moves release their original slots. Allows a swap in one commit.
        for span in spans {
            let mut query=tx.prepare("SELECT id FROM time_blocks WHERE start_utc<? AND end_utc>? AND task_id NOT IN (SELECT id FROM hidden_tasks)")?;
            for row in query.query_map(params![span.end_utc(), span.start_utc()], |r| {
                r.get::<_, String>(0)
            })? {
                if !moving.contains(&row?) {
                    return Err(CLASH.into());
                }
            }
        }
        for change in changes {
            match change {
                PlanChange::Create { title, span } => {
                    Self::write_card(
                        &tx,
                        CardDraft {
                            id: None,
                            title: Title::parse(title)?,
                            parent_id: None,
                            body_md: String::new(),
                            done: false,
                            deadline_utc: None,
                            checklist: Vec::new(),
                            block: *span,
                        },
                        None,
                        None,
                        None,
                    )?;
                }
                PlanChange::Schedule { target, span } => {
                    let id = &target.task_id;
                    let old = read_plan(&tx, id)?;
                    let original = planning::blocks(&tx, id)?;
                    if let Some(key) = &target.block_id {
                        if tx.execute(
                            "UPDATE time_blocks SET start_utc=?,end_utc=? WHERE id=? AND task_id=?",
                            params![span.start_utc(), span.end_utc(), key, id],
                        )? != 1
                        {
                            return Err(STALE.into());
                        }
                    } else {
                        tx.execute(
                            "INSERT INTO time_blocks(id,task_id,start_utc,end_utc) VALUES(?,?,?,?)",
                            params![
                                Uuid::new_v4().to_string(),
                                id,
                                span.start_utc(),
                                span.end_utc()
                            ],
                        )?;
                    }
                    if sync::is_enabled(&tx)? {
                        let saved = read_plan(&tx, id)?;
                        if old.task.parent_id.is_some() {
                            subtask_update::enqueue(&tx, &saved)?;
                        } else {
                            sync::queue_changes(&tx, Some(&old), &saved, &original)?;
                        }
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planner_domain::PlanTarget;
    fn slot(t: i64) -> TimeSpan {
        TimeSpan::new(t, t + 60).unwrap()
    }
    fn create(title: &str, t: Option<i64>) -> PlanChange {
        PlanChange::Create {
            title: title.into(),
            span: t.map(slot),
        }
    }
    fn schedule(store: &Store, name: &str, to: i64) -> PlanChange {
        let task = store
            .tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.title == name)
            .unwrap();
        let blocks = store.task_blocks(&task.id).unwrap();
        PlanChange::Schedule {
            target: PlanTarget {
                task_id: task.id,
                title: task.title,
                block_id: blocks.last().map(|b| b.id.clone()),
                blocks: blocks.into(),
            },
            span: slot(to),
        }
    }
    #[test]
    fn reopen_and_no_replay() {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let mut s = Store::open(&path).unwrap();
        let id = Uuid::new_v4();
        s.confirm_plan(id, &[create("Обед", None), create("Доклад", Some(160))], 0)
            .unwrap();
        let place = schedule(&s, "Обед", 160);
        let shift = schedule(&s, "Доклад", 220);
        assert!(s.confirm_plan(Uuid::new_v4(), &[place.clone()], 0).is_err());
        s.confirm_plan(Uuid::new_v4(), &[place, shift], 0).unwrap();
        drop(s);
        let mut s = Store::open(&path).unwrap();
        assert_eq!(
            s.blocks_between(TimeSpan::new(100, 300).unwrap())
                .unwrap()
                .len(),
            2
        );
        assert!(s.confirm_plan(id, &[create("Другая", None)], 0).is_err());
        assert!(s
            .confirm_plan(Uuid::new_v4(), &[create("обед", None)], 0)
            .is_err());
        assert_eq!(s.tasks().unwrap().len(), 2);
        drop(s);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn stale_hidden_and_overlapping() {
        let mut s = Store::open(Path::new(":memory:")).unwrap();
        let nonce = Uuid::new_v4();
        assert!(s
            .confirm_plan(nonce, &[create("A", Some(100)), create("B", Some(159))], 0)
            .is_err());
        assert!(s.tasks().unwrap().is_empty());
        s.confirm_plan(nonce, &[create("A", Some(100))], 0).unwrap();
        let change = schedule(&s, "A", 500);
        let id = s.tasks().unwrap()[0].id.clone();
        s.schedule(&id, slot(900)).unwrap();
        assert!(s.confirm_plan(Uuid::new_v4(), &[change], 0).is_err());
        let change = schedule(&s, "A", 600);
        s.trash_local(&id).unwrap();
        assert!(s.confirm_plan(Uuid::new_v4(), &[change], 0).is_err());
        assert!(s
            .confirm_plan(Uuid::new_v4(), &[create("B", Some(200))], 201)
            .is_err());
    }
    #[test]
    fn rollback_after_second_write() {
        let mut s = Store::open(Path::new(":memory:")).unwrap();
        s.0.execute_batch("CREATE TRIGGER fail_write BEFORE INSERT ON tasks WHEN NEW.title='B' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        let receipt = Uuid::new_v4();
        assert!(s
            .confirm_plan(receipt, &[create("A", Some(100)), create("B", None)], 0)
            .is_err());
        assert!(s.tasks().unwrap().is_empty());
        s.confirm_plan(receipt, &[create("A", Some(100))], 0)
            .unwrap();
    }
    #[test]
    fn plan_queues_only_confirmed_operations() {
        let mut db = Store::open(Path::new(":memory:")).unwrap();
        db.enable_sync().unwrap();
        db.confirm_plan(Uuid::new_v4(), &[create("Входящая", None)], 0)
            .unwrap();
        assert_eq!(db.queued_sync_operations().unwrap(), 1);
        assert_eq!(db.unplanned_ids().unwrap().len(), 1);
        let action = schedule(&db, "Входящая", 300);
        db.confirm_plan(Uuid::new_v4(), &[action.clone()], 0)
            .unwrap();
        assert!(db.unplanned_ids().unwrap().is_empty());
        assert_eq!(db.queued_sync_operations().unwrap(), 2);
        assert!(db.confirm_plan(Uuid::new_v4(), &[action], 0).is_err());
        assert_eq!(db.queued_sync_operations().unwrap(), 2);
        db.confirm_plan(Uuid::new_v4(), &[schedule(&db, "Входящая", 500)], 0)
            .unwrap();
        assert_eq!(db.queued_sync_operations().unwrap(), 3);
    }
    #[test]
    fn swap_keeps_ids() {
        let mut s = Store::open(Path::new(":memory:")).unwrap();
        s.confirm_plan(
            Uuid::new_v4(),
            &[create("A", Some(100)), create("B", Some(200))],
            0,
        )
        .unwrap();
        let before = s.blocks_between(TimeSpan::new(1, 500).unwrap()).unwrap();
        let changes = [schedule(&s, "A", 200), schedule(&s, "B", 100)];
        s.confirm_plan(Uuid::new_v4(), &changes, 0).unwrap();
        let after = s.blocks_between(TimeSpan::new(1, 500).unwrap()).unwrap();
        assert_eq!(before[0].id, after[1].id);
        assert_eq!(before[1].id, after[0].id);
    }
}
