//! The only write boundary for confirmed assistant proposals.
use super::*;
use planner_domain::{PlanChange, PlanTarget, Title};
use std::collections::HashSet;

const DUE: &str = "Срок должен измениться и быть в будущем.";
const REPEATED: &str = "Не совмещай завершение задачи с другими изменениями той же задачи.";
const DUPLICATE: &str =
    "Такая задача уже есть. Сними дубликат или предложи перенести существующую.";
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

/// A separate, explicitly requested projection for a previously resolved
/// visible task. It cannot be queried by sending a model-generated task ID.
pub struct ChatCard {
    pub description: String,
    pub labels: Labels,
    pub checklist: Vec<(String, bool)>,
    pub parent: Option<String>,
    pub children: ChildPreview,
}

impl Store {
    pub fn agent_card(&self, target: &PlanTarget) -> StoreResult<ChatCard> {
        let tx = self.0.unchecked_transaction()?;
        let plan = Self::current_target(&tx, target)?;
        let parent = if let Some(parent) = plan.task.parent_id {
            tx.query_row(
                "SELECT title FROM tasks WHERE id=? AND id NOT IN hidden_tasks",
                [parent],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        Ok(ChatCard {
            description: plan.task.body_md,
            labels: self.task_labels(&target.task_id)?.unwrap_or_default(),
            checklist: plan
                .checklist
                .into_iter()
                .map(|item| (item.title, item.done))
                .collect(),
            parent,
            children: self.child_preview(&target.task_id)?,
        })
    }

    fn current_target(tx: &Connection, target: &PlanTarget) -> StoreResult<TaskPlan> {
        let id = &target.task_id;
        if plan_log::has_draft(tx, id)?
            || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM hidden_tasks WHERE id=?)",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(STALE.into());
        }
        let old = read_plan(tx, id)?;
        if old.task.done
            || old.task.title != target.title
            || old.deadline_utc != target.deadline_utc
            || planning::blocks(tx, id)?.as_slice() != target.blocks.as_ref()
        {
            return Err(STALE.into());
        }
        Ok(old)
    }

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
        self.read_chat_tasks(false)
    }

    /// The opt-in planner tool counts unscheduled finished tasks too. No task
    /// descriptions, checklist contents, settings or hidden task IDs.
    pub fn agent_tasks(&self) -> StoreResult<Vec<ChatTask>> {
        self.read_chat_tasks(true)
    }

    fn read_chat_tasks(&self, include_completed: bool) -> StoreResult<Vec<ChatTask>> {
        let mut q = self.0.prepare(
            "SELECT t.id, t.title, t.done, t.deadline_utc, b.id, b.start_utc, b.end_utc
             FROM tasks t LEFT JOIN time_blocks b ON b.task_id=t.id
             WHERE t.id NOT IN (SELECT id FROM hidden_tasks) AND (?1 OR NOT t.done OR b.id IS NOT NULL)
             ORDER BY t.rowid DESC, b.rowid",
        )?;
        let mut rows = q.query([include_completed])?;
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
    /// Read-only preview. Only these fixed messages may be used as tool feedback.
    /// Validation is run again after the user selects a subset.
    pub fn check_plan(&self, changes: &[PlanChange], now: i64) -> Result<(), &'static str> {
        let invalid = "Проверь пункты, даты и длительность. Изменений нет.";
        if !(1..=16).contains(&changes.len()) {
            return Err(invalid);
        }
        let tx = self.0.unchecked_transaction().map_err(|_| invalid)?;
        Self::validate_plan(&tx, changes, now).map_err(|error| {
            let text = error.to_string();
            [DUE, REPEATED, DUPLICATE, STALE, CLASH]
                .into_iter()
                .find(|s| *s == text)
                .unwrap_or(invalid)
        })
    }

    fn validate_plan(tx: &Connection, changes: &[PlanChange], now: i64) -> StoreResult<()> {
        let mut moving = HashSet::new();
        let mut updating = HashSet::new();
        let mut completing = HashSet::new();
        let mut scheduled = HashSet::new();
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
                PlanChange::Create {
                    title,
                    deadline_utc,
                    ..
                } => {
                    if deadline_utc.is_some_and(|at| at < now) {
                        return Err(DUE.into());
                    }
                    Title::parse(title)?;
                    let normalized = title.trim().to_lowercase();
                    if !titles.insert(normalized) {
                        return Err(DUPLICATE.into());
                    }
                }
                PlanChange::Schedule { target, .. }
                | PlanChange::Deadline { target, .. }
                | PlanChange::Complete { target } => {
                    let id = &target.task_id;
                    Self::current_target(tx, target)?;
                    match change {
                        PlanChange::Deadline { at, .. } => {
                            if *at < now || Some(*at) == target.deadline_utc || !updating.insert(id)
                            {
                                return Err(DUE.into());
                            }
                            continue;
                        }
                        PlanChange::Complete { .. } => {
                            if !updating.insert(id) {
                                return Err(REPEATED.into());
                            }
                            completing.insert(id);
                            continue;
                        }
                        _ => {}
                    }
                    let PlanChange::Schedule { span, .. } = change else {
                        return Err(STALE.into());
                    };
                    scheduled.insert(id);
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
        if !scheduled.is_disjoint(&completing) {
            return Err(REPEATED.into());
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
        Ok(())
    }

    pub fn confirm_plan(
        &mut self,
        receipt: Uuid,
        changes: &[PlanChange],
        now: i64,
    ) -> StoreResult<()> {
        let bits = ((1u32 << changes.len().min(16)) - 1) as u16;
        self.confirm_selected(receipt, changes, bits, now)
    }

    /// The bit mask identifies the original proposal rows, in review order.
    pub fn confirm_selected(
        &mut self,
        receipt: Uuid,
        choices: &[PlanChange],
        mask: u16,
        now: i64,
    ) -> StoreResult<()> {
        if choices.is_empty()
            || choices.len() > 16
            || mask == 0
            || ((mask as usize) >> choices.len()) != 0
        {
            return Err("Выбери от 1 до 16 изменений.".into());
        }
        let accepted: Vec<_> = choices
            .iter()
            .enumerate()
            .filter_map(|(i, c)| (mask & (1 << i) != 0).then_some(c.clone()))
            .collect();
        let changes = accepted.as_slice();
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        plan_log::reserve(&tx, receipt)?;
        let mut undo = Vec::new();
        Self::validate_plan(&tx, changes, now)?;
        for change in changes {
            match change {
                PlanChange::Create {
                    title,
                    span,
                    deadline_utc,
                } => {
                    let created = Self::write_card(
                        &tx,
                        CardDraft {
                            id: None,
                            title: Title::parse(title)?,
                            parent_id: None,
                            body_md: String::new(),
                            done: false,
                            deadline_utc: *deadline_utc,
                            checklist: Vec::new(),
                            block: *span,
                        },
                        None,
                        None,
                        None,
                    )?;
                    undo.push(plan_log::Step::created(created.task.id));
                }
                PlanChange::Schedule { target, .. }
                | PlanChange::Deadline { target, .. }
                | PlanChange::Complete { target } => {
                    let id = &target.task_id;
                    let old = read_plan(&tx, id)?;
                    let original = planning::blocks(&tx, id)?;
                    if let PlanChange::Schedule { span, .. } = change {
                        if let Some(key) = &target.block_id {
                            let previous =
                                original.iter().find(|b| &b.id == key).ok_or(STALE)?.span;
                            undo.push(plan_log::Step::block(id, key, Some(previous)));
                            if tx.execute(
                            "UPDATE time_blocks SET start_utc=?,end_utc=? WHERE id=? AND task_id=?",
                            params![span.start_utc(), span.end_utc(), key, id],
                        )? != 1
                        {
                            return Err(STALE.into());
                        }
                        } else {
                            let key = Uuid::new_v4().to_string();
                            undo.push(plan_log::Step::block(id, &key, None));
                            tx.execute(
                            "INSERT INTO time_blocks(id,task_id,start_utc,end_utc) VALUES(?,?,?,?)",
                            params![key, id, span.start_utc(), span.end_utc()],
                        )?;
                        }
                    } else {
                        undo.push(plan_log::Step::State {
                            task: id.clone(),
                            deadline: old.deadline_utc,
                            done: old.task.done,
                        });
                        let changed = match change {
                            PlanChange::Deadline { at, .. } => tx.execute(
                                "UPDATE tasks SET deadline_utc=? WHERE id=?",
                                params![at, id],
                            )?,
                            PlanChange::Complete { .. } => {
                                tx.execute("UPDATE tasks SET done=1 WHERE id=?", [id])?
                            }
                            _ => return Err(STALE.into()),
                        };
                        if changed != 1 {
                            return Err(STALE.into());
                        }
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
        plan_log::record(&tx, receipt, mask, undo)?;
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
            deadline_utc: None,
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
                deadline_utc: store.task_plan(&task.id).unwrap().deadline_utc,
                task_id: task.id,
                title: task.title,
                block_id: blocks.last().map(|b| b.id.clone()),
                blocks: blocks.into(),
            },
            span: slot(to),
        }
    }
    fn target(db: &Store, name: &str) -> PlanTarget {
        let PlanChange::Schedule { target, .. } = schedule(db, name, 300) else {
            unreachable!()
        };
        target
    }

    #[test]
    fn completion_deadline_rollback_reopen_and_undo() {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let receipt = Uuid::new_v4();
        let mut db = Store::open(&path).unwrap();
        db.enable_sync().unwrap();
        db.confirm_plan(Uuid::new_v4(), &[create("A", None), create("B", None)], 0)
            .unwrap();
        let a = target(&db, "A");
        let b = target(&db, "B");
        let changes = [
            PlanChange::Deadline {
                target: a.clone(),
                at: 200,
            },
            PlanChange::Complete { target: b.clone() },
            PlanChange::Create {
                title: "C".into(),
                span: None,
                deadline_utc: Some(500),
            },
        ];
        assert!(db.check_plan(&changes, 100).is_ok());
        assert!(db.check_plan(&changes, 300).is_err());
        assert_eq!(db.queued_sync_operations().unwrap(), 2);
        db.0.execute_batch("CREATE TRIGGER stop_complete BEFORE UPDATE OF done ON tasks WHEN NEW.title='B' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        assert!(db.confirm_plan(receipt, &changes, 100).is_err());
        assert_eq!(db.queued_sync_operations().unwrap(), 2);
        drop(db);
        let mut db = Store::open(&path).unwrap();
        assert_eq!(db.plan_decision(receipt).unwrap(), PlanDecision::Pending);
        assert_eq!(db.task_plan(&a.task_id).unwrap().deadline_utc, None);
        assert!(!db.task_plan(&b.task_id).unwrap().task.done);
        assert_eq!(db.tasks().unwrap().len(), 2);
        db.0.execute_batch("DROP TRIGGER stop_complete;").unwrap();
        db.confirm_plan(receipt, &changes, 100).unwrap();
        // The new card has separate create and set-deadline operations.
        assert_eq!(db.queued_sync_operations().unwrap(), 6);
        drop(db);
        let mut db = Store::open(&path).unwrap();
        assert_eq!(
            db.plan_decision(receipt).unwrap(),
            PlanDecision::Accepted(7)
        );
        assert_eq!(db.task_plan(&a.task_id).unwrap().deadline_utc, Some(200));
        assert!(db.task_plan(&b.task_id).unwrap().task.done);
        let c = target(&db, "C");
        assert_eq!(db.task_plan(&c.task_id).unwrap().deadline_utc, Some(500));
        assert!(db.confirm_plan(receipt, &changes, 100).is_err());
        db.undo_plan(receipt, 7).unwrap();
        drop(db);
        let db = Store::open(&path).unwrap();
        assert_eq!(
            db.plan_decision(receipt).unwrap(),
            PlanDecision::Reverted(7)
        );
        assert_eq!(db.task_plan(&a.task_id).unwrap().deadline_utc, None);
        assert!(!db.task_plan(&b.task_id).unwrap().task.done);
        assert!(db.hidden_tasks().unwrap().contains(&c.task_id));
        assert_eq!(db.queued_sync_operations().unwrap(), 8);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn stale_or_contradictory_state_is_rejected_as_a_group() {
        let mut db = Store::open(Path::new(":memory:")).unwrap();
        db.confirm_plan(Uuid::new_v4(), &[create("A", None)], 0)
            .unwrap();
        let a = target(&db, "A");
        let done = PlanChange::Complete { target: a.clone() };
        let due = PlanChange::Deadline {
            target: a.clone(),
            at: 200,
        };
        let movement = schedule(&db, "A", 250);
        for bad in [
            vec![done.clone(), done.clone()],
            vec![due.clone(), due.clone()],
            vec![due.clone(), done.clone()],
            vec![movement, done.clone()],
        ] {
            assert!(db.check_plan(&bad, 100).is_err());
            assert!(db.confirm_plan(Uuid::new_v4(), &bad, 100).is_err());
        }
        db.confirm_plan(Uuid::new_v4(), &[due], 100).unwrap();
        assert!(db
            .confirm_plan(Uuid::new_v4(), &[create("No", None), done], 100)
            .is_err());
        assert_eq!(db.tasks().unwrap().len(), 1);
        let id = Uuid::new_v4();
        db.confirm_plan(
            id,
            &[PlanChange::Complete {
                target: target(&db, "A"),
            }],
            100,
        )
        .unwrap();
        db.0.execute("UPDATE tasks SET title='После' WHERE id=?", [&a.task_id])
            .unwrap();
        assert!(db.undo_plan(id, 1).is_err());
        assert!(db.task_plan(&a.task_id).unwrap().task.done);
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
        assert!(s
            .confirm_plan(Uuid::new_v4(), std::slice::from_ref(&place), 0)
            .is_err());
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
        db.confirm_plan(Uuid::new_v4(), std::slice::from_ref(&action), 0)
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

    #[test]
    fn choices_across_restart_and_reversible_partial_plan() {
        let path = std::env::temp_dir().join(format!("dayvector-{}.sqlite", Uuid::new_v4()));
        let id = Uuid::new_v4();
        let changes;
        {
            let mut db = Store::open(&path).unwrap();
            db.confirm_plan(Uuid::new_v4(), &[create("До", Some(100))], 0)
                .unwrap();
            changes = [
                schedule(&db, "До", 200),
                create("Нет", None),
                create("Да", Some(100)),
            ];
            assert!(db.confirm_selected(id, &changes, 0, 0).is_err());
            assert!(db.confirm_selected(id, &changes, 8, 0).is_err());
            assert_eq!(db.plan_decision(id).unwrap(), PlanDecision::Pending);
            db.confirm_selected(id, &changes, 5, 0).unwrap();
        }
        {
            let mut db = Store::open(&path).unwrap();
            assert_eq!(db.plan_decision(id).unwrap(), PlanDecision::Accepted(5));
            assert_eq!(db.tasks().unwrap().len(), 2);
            assert!(db.tasks().unwrap().iter().all(|t| t.title != "Нет"));
            assert!(db.undo_plan(id, 1).is_err());
            assert!(db.reject_plan(id).is_err());
            db.undo_plan(id, 5).unwrap();
            assert_eq!(db.plan_decision(id).unwrap(), PlanDecision::Reverted(5));
            let made = db
                .tasks()
                .unwrap()
                .into_iter()
                .find(|t| t.title == "Да")
                .unwrap();
            assert!(db.hidden_tasks().unwrap().contains(&made.id));
            assert_eq!(db.chat_tasks().unwrap()[0].blocks[0].span, slot(100));
            assert!(db.undo_plan(id, 5).is_err());
            assert!(db.confirm_selected(id, &changes, 5, 0).is_err());
            let rejected = Uuid::new_v4();
            db.reject_plan(rejected).unwrap();
            assert_eq!(db.plan_decision(rejected).unwrap(), PlanDecision::Rejected);
            assert!(db
                .confirm_plan(rejected, &[create("Запрещено", None)], 0)
                .is_err());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn conflicts_drafts_and_new_edits_protect_the_whole_group() {
        for kind in 0..7 {
            let mut db = Store::open(Path::new(":memory:")).unwrap();
            db.confirm_plan(Uuid::new_v4(), &[create("Утро", Some(100))], 0)
                .unwrap();
            let id = Uuid::new_v4();
            db.confirm_plan(id, &[create("Дело", None), schedule(&db, "Утро", 300)], 0)
                .unwrap();
            let new = db
                .tasks()
                .unwrap()
                .into_iter()
                .find(|t| t.title == "Дело")
                .unwrap()
                .id;
            match kind{
                0=>db.confirm_plan(Uuid::new_v4(),&[create("Помеха",Some(100))],0).unwrap(),
                1=>db.put_draft(&format!("edit:{new}"),"{}").unwrap(),
                2=>{db.0.execute("UPDATE tasks SET body_md='Новое' WHERE id=?",[&new]).unwrap();},
                3=>{db.0.execute("INSERT INTO task_reminders(task_id,minutes) VALUES(?,5)",[&new]).unwrap();},
                4=>{db.0.execute("INSERT INTO tasks(id,title,parent_id) VALUES('child','Подзадача',?)",[&new]).unwrap();},
                5=>{db.0.execute("UPDATE tasks SET done=1 WHERE id=?",[&new]).unwrap();},
                _=>db.0.execute_batch("CREATE TRIGGER stop_undo BEFORE UPDATE ON time_blocks BEGIN SELECT RAISE(ABORT,'undo'); END;").unwrap(),
            }
            assert!(db.undo_plan(id, 3).is_err());
            assert_eq!(db.plan_decision(id).unwrap(), PlanDecision::Accepted(3));
            assert_eq!(db.blocks_between(slot(300)).unwrap().len(), 1);
            assert!(db.hidden_tasks().unwrap().is_empty());
        }
    }

    #[test]
    fn undo_swap_and_unschedule_preserve_ids_and_queue_compensation() {
        let mut db = Store::open(Path::new(":memory:")).unwrap();
        db.enable_sync().unwrap();
        db.confirm_plan(
            Uuid::new_v4(),
            &[
                create("A", Some(100)),
                create("B", Some(300)),
                create("C", None),
            ],
            0,
        )
        .unwrap();
        let day = TimeSpan::new(1, 900).unwrap();
        let original = db.blocks_between(day).unwrap();
        let id = Uuid::new_v4();
        let items = [
            schedule(&db, "A", 300),
            schedule(&db, "B", 100),
            schedule(&db, "C", 500),
        ];
        db.confirm_plan(id, &items, 0).unwrap();
        let ops = db.queued_sync_operations().unwrap();
        db.undo_plan(id, 7).unwrap();
        assert_eq!(original, db.blocks_between(day).unwrap());
        assert_eq!(db.queued_sync_operations().unwrap(), ops + 3);
    }
    #[test]
    fn changed_deadline_rejects_an_old_move() {
        let mut db = Store::open(Path::new(":memory:")).unwrap();
        db.confirm_plan(Uuid::new_v4(), &[create("A", None)], 0)
            .unwrap();
        let move_it = schedule(&db, "A", 300);
        db.0.execute("UPDATE tasks SET deadline_utc=90", [])
            .unwrap();
        assert!(db.confirm_plan(Uuid::new_v4(), &[move_it], 0).is_err());
    }
}
