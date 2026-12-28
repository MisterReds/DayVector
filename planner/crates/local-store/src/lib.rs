mod task_list;
pub use task_list::{ChildPreview, ListHit, ListTask};
mod vault_crypto;
pub use vault_crypto::VAULT_LIMIT;
pub use portable::vault::{VaultPreview, VaultReport, Conflict};
pub use portable::vault::folder::{FolderCatalog, FolderMark, FolderPlan, FolderWrite};
pub mod task_import;
pub mod reminders;
mod today;
pub use today::DayItem;
pub mod sqlite_preview;
mod assistant;
mod plan_log;
pub use plan_log::PlanDecision;
pub use assistant::{ChatCard, ChatTask};
mod knowledge;
pub use knowledge::{Entry,EntryText,EntryFilter};
mod planning;
pub use planning::{AgendaLine, Labels, PlanningEdit};
mod editor;
mod portable;
pub use portable::{PortableCounts, PortableImport, PORTABLE_LIMIT};
mod mods;
mod recovery;
pub use recovery::{ConflictChoice, ConflictPreview, ConflictSummary, RecoveryState};
mod subtask_dispatch;
mod subtask_receive;
mod subtask_update;
mod child_review;
pub use child_review::ChildReview;
mod sync_cycle;
pub use sync_cycle::SyncSummary;
mod sync;
pub use mods::{LocalModButton, LocalModInfo};
use planner_domain::{CardDraft, ChecklistItem, Command, Task, TaskPlan, TimeBlock, TimeSpan};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{error::Error, path::Path};
use uuid::Uuid;

pub type StoreResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub struct Store(Connection);

impl Store {
    pub fn open(path: &Path) -> StoreResult<Self> {
        let mut db = Connection::open(path)?;
        #[cfg(unix)]
        if path != Path::new(":memory:") {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        const MIGRATIONS: [&str; 5] = [
            include_str!("schema.sql"),
            include_str!("migration_002_task_body.sql"),
            include_str!("migration_003_time_blocks.sql"),
            include_str!("migration_004_task_plan.sql"),
            include_str!("migration_005_mods.sql"),
        ];
        let Some(pending) = MIGRATIONS
            .get(version.min(5) as usize..)
            .filter(|_| version <= 23)
        else {
            return Err(format!("Неподдерживаемая версия базы данных ({version}).").into());
        };
        for migration in pending {
            tx.execute_batch(migration)?;
        }
        if version < 6 {
            sync::initialize(&tx)?;
        }
        if version < 7 {
            recovery::initialize(&tx)?;
        }
        if version < 8 {
            tx.execute_batch(include_str!("migration_006_task_parent.sql"))?;
        }
        if version < 9 {
            tx.execute_batch(include_str!("migration_009_subtask_intent.sql"))?;
        }
        if version < 10 {
            tx.execute_batch(include_str!("migration_010_subtask_dispatch.sql"))?;
        }
        if version < 11 {
            tx.execute_batch(include_str!("migration_011_subtask_receive.sql"))?;
        }
        if version < 12 {
            tx.execute_batch(include_str!("migration_012_subtask_plan_checkpoint.sql"))?;
        }
        if version < 13 {
            tx.execute_batch(include_str!("migration_013_local_subtask_origin.sql"))?;
        }
        if version < 14 {
            tx.execute_batch(include_str!("migration_014_mod_previous.sql"))?;
        }
        if version < 15 {
            tx.execute_batch(include_str!("migration_015_subtask_updates.sql"))?;
        }
        if version < 16 {
            tx.execute_batch(include_str!("migration_016_child_review.sql"))?;
            child_review::reconsider_old(&tx)?;
        }
        if version < 17 {
            tx.execute_batch(include_str!("migration_017_editor.sql"))?;
        }
        if version < 18 {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS task_labels(
                task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
                project TEXT NOT NULL, tags TEXT NOT NULL) STRICT;
                PRAGMA user_version=18;")?;
        }
        if version < 19 { tx.execute_batch(include_str!("migration_019_knowledge.sql"))?; }
        if version < 20 { tx.execute_batch(include_str!("migration_020_reminders.sql"))?; }
        if version < 21 { tx.execute_batch(include_str!("migration_021_exchange.sql"))?; }
        if version < 22 { tx.execute_batch(include_str!("migration_022_task_import.sql"))?; }
        if version < 23 { tx.execute_batch(include_str!("migration_023_plan_decisions.sql"))?; }
        tx.commit()?;
        reminders::observe(&db);
        Ok(Self(db))
    }

    pub fn tasks(&self) -> StoreResult<Vec<Task>> {
        read_tasks(&self.0)
    }

    pub fn schedule(&self, task_id: &str, span: TimeSpan) -> StoreResult<String> {
        let id = Uuid::new_v4().to_string();
        self.0.execute(
            "INSERT INTO time_blocks (id, task_id, start_utc, end_utc) VALUES (?1, ?2, ?3, ?4)",
            params![id, task_id, span.start_utc(), span.end_utc()],
        )?;
        Ok(id)
    }

    pub fn move_block(&self, id: &str, span: TimeSpan) -> StoreResult<()> {
        if self.0.execute(
            "UPDATE time_blocks SET start_utc = ?1, end_utc = ?2 WHERE id = ?3",
            params![span.start_utc(), span.end_utc(), id],
        )? == 0
        {
            return Err("Блок расписания не найден.".into());
        }
        Ok(())
    }

    /// Includes blocks overlapping the window, even if they started earlier.
    /// The caller converts local-day boundaries to UTC before querying.
    pub fn blocks_between(&self, window: TimeSpan) -> StoreResult<Vec<TimeBlock>> {
        let mut query = self.0.prepare(
            "SELECT id, task_id, start_utc, end_utc FROM time_blocks
             WHERE start_utc < ?2 AND end_utc > ?1
             ORDER BY start_utc, id",
        )?;
        let rows = query.query_map(params![window.start_utc(), window.end_utc()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get(2)?,
                row.get(3)?,
            ))
        })?;
        rows.map(|row| {
            let (id, task_id, start, end) = row?;
            Ok(TimeBlock {
                id,
                task_id,
                span: TimeSpan::new(start, end)?,
            })
        })
        .collect()
    }

    /// Read the card, its first inserted block and its checklist.
    pub fn task_plan(&self, id: &str) -> StoreResult<TaskPlan> {
        read_plan(&self.0, id)
    }

    pub fn overdue(&self, now_utc: i64) -> StoreResult<Vec<Task>> {
        let mut query = self.0.prepare(
            "SELECT id, title, done, body_md, parent_id FROM tasks
             WHERE NOT done AND deadline_utc < ?1 ORDER BY deadline_utc, rowid",
        )?;
        let rows = query.query_map([now_utc], read_task_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Commit title, notes, state, deadline, block and checklist together.
    /// The first block keeps its identity when moved; other blocks are untouched.
    pub fn save_card(&mut self, draft: CardDraft) -> StoreResult<TaskPlan> {
        self.save_card_checked(draft, None)
    }

    pub fn save_card_checked(
        &mut self,
        draft: CardDraft,
        expected: Option<&TaskPlan>,
    ) -> StoreResult<TaskPlan> {
        self.commit_editor(draft, expected, None)
    }

    /// A failed card write keeps the partial input available for recovery.
    pub fn commit_editor(
        &mut self,
        draft: CardDraft,
        expected: Option<&TaskPlan>,
        slot: Option<&str>,
    ) -> StoreResult<TaskPlan> {
        self.commit_planned(draft,expected,slot,None)
    }

    pub fn commit_planned(
        &mut self, draft: CardDraft, expected: Option<&TaskPlan>, slot: Option<&str>,
        edit: Option<PlanningEdit<'_>>,
    ) -> StoreResult<TaskPlan> {
        let tx = self.0.transaction()?;
        let saved = Self::write_card(&tx, draft, expected, slot, edit)?;
        tx.commit()?;
        Ok(saved)
    }

    fn write_card(
        tx: &rusqlite::Transaction<'_>, draft: CardDraft, expected: Option<&TaskPlan>,
        slot: Option<&str>, edit: Option<PlanningEdit<'_>>,
    ) -> StoreResult<TaskPlan> {
        let is_new = draft.id.is_none();
        let id = draft.id.unwrap_or_else(|| Uuid::new_v4().to_string());
        if let Some(parent_id) = draft.parent_id.as_deref() {
            if parent_id == id {
                return Err("Задача не может быть родителем самой себе.".into());
            }
            let cycle: bool = tx.query_row(
                "WITH RECURSIVE ancestors(id) AS (
                    SELECT ?1 UNION
                    SELECT tasks.parent_id FROM tasks JOIN ancestors ON tasks.id=ancestors.id
                    WHERE tasks.parent_id IS NOT NULL
                 ) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=?2)",
                params![parent_id, id],
                |row| row.get(0),
            )?;
            if cycle {
                return Err("Нельзя переместить задачу внутрь её подзадачи.".into());
            }
        }
        let previous = if is_new {
            None
        } else {
            Some(read_plan(tx, &id)?)
        };
        if let Some(expected) = expected {
            if previous.as_ref() != Some(expected) {
                return Err(
                    "Карточка изменилась на другом устройстве. Твой черновик остаётся на экране."
                        .into(),
                );
            }
        }
        if previous.as_ref().is_some_and(|plan| {
            plan.task.parent_id != draft.parent_id
        }) {
            return Err("До поддержки синхронизации нельзя превращать задачу в подзадачу и обратно.".into());
        }
        let original = planning::blocks(tx,&id)?;
        if edit.as_ref().is_some_and(|e| e.expected != original) {
            return Err("Расписание изменилось. Открой карточку заново.".into());
        }
        let task_args = params![
            id,
            draft.title.as_str(),
            draft.body_md,
            draft.done,
            draft.deadline_utc,
            draft.parent_id
        ];
        if is_new {
            tx.execute(
                "INSERT INTO tasks (id,title,body_md,done,deadline_utc,parent_id) VALUES (?1,?2,?3,?4,?5,?6)",
                task_args,
            )?;
        } else if tx.execute(
            "UPDATE tasks SET title=?2, body_md=?3, done=?4, deadline_utc=?5, parent_id=?6 WHERE id=?1",
            task_args,
        )? == 0
        {
            return Err("Задача не найдена.".into());
        }

        let old = read_plan(tx, &id)?;
        match (old.block, draft.block) {
            (Some(previous), Some(span)) => {
                tx.execute(
                    "UPDATE time_blocks SET start_utc=?2, end_utc=?3 WHERE id=?1",
                    params![previous.id, span.start_utc(), span.end_utc()],
                )?;
            }
            (Some(previous), None) => {
                tx.execute("DELETE FROM time_blocks WHERE id=?1", [previous.id])?;
            }
            (None, Some(span)) => {
                tx.execute(
                    "INSERT INTO time_blocks (id,task_id,start_utc,end_utc) VALUES (?1,?2,?3,?4)",
                    params![
                        Uuid::new_v4().to_string(),
                        id,
                        span.start_utc(),
                        span.end_utc()
                    ],
                )?;
            }
            (None, None) => (),
        }

        // Validate before replacing rows; duplicate IDs also roll back the transaction.
        for item in &draft.checklist {
            if let Some(item_id) = &item.id {
                if !old.checklist.iter().any(|existing| &existing.id == item_id) {
                    return Err("Изменился состав чек-листа. Откройте задачу заново.".into());
                }
            }
        }
        tx.execute("DELETE FROM checklist_items WHERE task_id=?1", [&id])?;
        for (i, item) in draft.checklist.into_iter().enumerate() {
            tx.execute(
                "INSERT INTO checklist_items (id,task_id,title,done,position) VALUES (?1,?2,?3,?4,?5)",
                params![item.id.unwrap_or_else(|| Uuid::new_v4().to_string()), id, item.title.as_str(), item.done, i],
            )?;
        }
        if let Some(changes)=edit { changes.apply(tx,&id)?; }
        let saved = read_plan(tx, &id)?;
        if sync::is_enabled(tx)? {
            if saved.task.parent_id.is_none() {
                sync::queue_changes(tx, previous.as_ref(), &saved, &original)?;
            } else if is_new {
                // This is a local intent, not a frozen request. The negotiated
                // dispatcher must read the then-current plan before freezing it.
                tx.execute(
                    "INSERT INTO subtask_create_intents (op_id,task_id) VALUES (?1,?2)",
                    params![Uuid::new_v4().to_string(), id],
                )?;
            } else {
                subtask_update::enqueue(tx, &saved)?;
            }
        } else if is_new && saved.task.parent_id.is_some() {
            tx.execute(
                "INSERT INTO local_subtask_before_sync (task_id) VALUES (?1)",
                [&id],
            )?;
        }
        if let Some(slot) = slot {
            tx.execute("DELETE FROM editor_drafts WHERE slot=?1", [slot])?;
        }
        Ok(saved)
    }

    /// Return the snapshot belonging to this commit. A failed read rolls back the write.
    pub fn apply(&mut self, command: Command) -> StoreResult<Vec<Task>> {
        let tx = self.0.transaction()?;
        match command {
            Command::Add(title) => {
                tx.execute(
                    "INSERT INTO tasks (id, title) VALUES (?1, ?2)",
                    params![Uuid::new_v4().to_string(), title.as_str()],
                )?;
            }
            Command::Edit { id, title, body_md } => {
                if tx.execute(
                    "UPDATE tasks SET title = ?1, body_md = ?2 WHERE id = ?3",
                    params![title.as_str(), body_md, id],
                )? == 0
                {
                    return Err("Задача не найдена.".into());
                }
            }
            Command::SetDone { id, done } => {
                if tx.execute(
                    "UPDATE tasks SET done = ?1 WHERE id = ?2",
                    params![done, id],
                )? == 0
                {
                    return Err("Задача не найдена.".into());
                }
            }
        }
        let tasks = read_tasks(&tx)?;
        tx.commit()?;
        Ok(tasks)
    }
}

fn read_tasks(db: &Connection) -> StoreResult<Vec<Task>> {
    let mut query = db.prepare("SELECT id, title, done, body_md, parent_id FROM tasks ORDER BY rowid")?;
    let rows = query.query_map([], read_task_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn read_task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        title: row.get(1)?,
        done: row.get(2)?,
        body_md: row.get(3)?,
        parent_id: row.get(4)?,
    })
}

fn read_plan(db: &Connection, id: &str) -> StoreResult<TaskPlan> {
    let (task, deadline_utc) = db.query_row(
        "SELECT id,title,done,body_md,parent_id,deadline_utc FROM tasks WHERE id=?1",
        [id],
        |r| Ok((read_task_row(r)?, r.get(5)?)),
    )?;
    let block = db
        .query_row(
            "SELECT id,start_utc,end_utc FROM time_blocks WHERE task_id=?1 ORDER BY rowid LIMIT 1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .map(|(id, start, end)| {
            Ok::<_, &'static str>(TimeBlock {
                id,
                task_id: task.id.clone(),
                span: TimeSpan::new(start, end)?,
            })
        })
        .transpose()?;
    let mut statement =
        db.prepare("SELECT id,title,done FROM checklist_items WHERE task_id=?1 ORDER BY position")?;
    let checklist = statement
        .query_map([id], |r| {
            Ok(ChecklistItem {
                id: r.get(0)?,
                title: r.get(1)?,
                done: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(TaskPlan {
        task,
        deadline_utc,
        block,
        checklist,
    })
}
