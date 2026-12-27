//! A task with blocks reminds at each distinct start. Only tasks without blocks
//! use the deadline. UTC instants are independent of the display time zone.
use super::{Store, StoreResult};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::sync::atomic::{AtomicU64, Ordering};

static REVISION: AtomicU64 = AtomicU64::new(1);
static EXCHANGE: AtomicU64 = AtomicU64::new(1);
pub fn exchange_revision() -> u64 {
    EXCHANGE.load(Ordering::Relaxed)
}

pub(super) fn observe(db: &Connection) {
    db.update_hook(Some(|_, _: &str, table: &str, _: i64| {
        if matches!(
            table,
            "tasks" | "time_blocks" | "task_reminders" | "local_trash"
        ) {
            REVISION.fetch_add(1, Ordering::Relaxed);
            EXCHANGE.fetch_add(1, Ordering::Relaxed);
        } else if matches!(table, "knowledge" | "task_labels" | "checklist_items") {
            EXCHANGE.fetch_add(1, Ordering::Relaxed);
        }
    }));
}

/// An inexpensive hint across the process's SQLite connections, including sync.
/// The receiver reconciles again on cold start, even if this hint was missed.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edit {
    pub before: Option<u16>,
    pub after: Option<u16>,
}
pub(super) fn read(db: &Connection, id: &str) -> StoreResult<Option<u16>> {
    Ok(db
        .query_row(
            "SELECT minutes FROM task_reminders WHERE task_id=?",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}
pub(super) fn write(db: &Connection, id: &str, edit: Edit) -> StoreResult<()> {
    if read(db, id)? != edit.before {
        return Err("Напоминание изменилось. Открой задачу заново.".into());
    }
    if let Some(minutes) = edit.after {
        let has_time:bool=db.query_row("SELECT deadline_utc IS NOT NULL OR EXISTS(SELECT 1 FROM time_blocks WHERE task_id=t.id) FROM tasks t WHERE id=?", [id], |r|r.get(0))?;
        if !has_time {
            return Err(
                "Укажи начало блока или срок для напоминания. Можно также выключить напоминание."
                    .into(),
            );
        }
        if minutes > 10080 {
            return Err("Напоминание можно поставить максимум за неделю.".into());
        }
        db.execute("INSERT INTO task_reminders(task_id,minutes) VALUES(?,?) ON CONFLICT(task_id) DO UPDATE SET minutes=excluded.minutes", params![id,minutes])?;
    } else {
        db.execute("DELETE FROM task_reminders WHERE task_id=?", [id])?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub id: i64,
    pub title: String,
    pub anchor: i64,
    pub due: i64,
    pub deadline: bool,
}
#[derive(Debug)]
pub struct Schedule {
    pub cancel: Vec<i64>,
    pub ready: Vec<Alert>,
    pub next: Option<i64>,
}
/// Delivery is useful for at most an hour past the actual start. A snooze can
/// still fire later. A previously delivered reminder stays delivered on restart.
const GRACE: i64 = 3600;

impl Store {
    pub fn reminder(&self, id: &str) -> StoreResult<Option<u16>> {
        read(&self.0, id)
    }
    pub fn reminder_task(&self, event: i64) -> StoreResult<Option<String>> {
        Ok(self.0.query_row("SELECT t.id FROM reminder_queue q JOIN tasks t ON t.id=q.task_id JOIN task_reminders r ON r.task_id=t.id WHERE q.id=? AND NOT t.done AND t.id NOT IN hidden_tasks", [event],|r|r.get(0)).optional()?)
    }
    /// Serialized by the Android scheduler. A notification uses the stable row
    /// ID as tag, so re-posting after death between notify and ack replaces it.
    pub fn reminders(&mut self, now: i64, snooze: Option<(i64, i64)>) -> StoreResult<Schedule> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS desired_alerts(task_id TEXT NOT NULL,anchor INTEGER NOT NULL,minutes INTEGER NOT NULL,deadline INTEGER NOT NULL,PRIMARY KEY(task_id,anchor,minutes)) WITHOUT ROWID;
        DELETE FROM desired_alerts;")?;
        tx.execute("INSERT OR IGNORE INTO desired_alerts
            SELECT t.id,COALESCE(b.start_utc,t.deadline_utc),r.minutes,b.id IS NULL
            FROM task_reminders r JOIN tasks t ON t.id=r.task_id
            LEFT JOIN time_blocks b ON b.task_id=t.id
            WHERE NOT t.done AND t.id NOT IN hidden_tasks AND COALESCE(b.start_utc,t.deadline_utc)>=?", [now-GRACE])?;
        let mut cancel = Vec::new();
        {
            let mut stmt=tx.prepare("DELETE FROM reminder_queue AS q WHERE NOT EXISTS(
                SELECT 1 FROM desired_alerts d WHERE (d.task_id,d.anchor,d.minutes)=(q.task_id,q.anchor,q.minutes))
                AND NOT (q.due>q.anchor AND q.due>=? AND EXISTS(
                    SELECT 1 FROM task_reminders r JOIN tasks t ON t.id=r.task_id LEFT JOIN time_blocks b ON b.task_id=t.id
                    WHERE t.id=q.task_id AND NOT t.done AND t.id NOT IN hidden_tasks AND r.minutes=q.minutes AND COALESCE(b.start_utc,t.deadline_utc)=q.anchor))
                RETURNING id,sent")?;
            let mut rows = stmt.query([now - GRACE])?;
            while let Some(row) = rows.next()? {
                if row.get::<_, Option<i64>>(1)?.is_some() {
                    cancel.push(row.get(0)?)
                }
            }
        }
        tx.execute("INSERT INTO reminder_queue(task_id,anchor,minutes,due)
            SELECT d.task_id,d.anchor,d.minutes,d.anchor-60*d.minutes FROM desired_alerts d WHERE NOT EXISTS(
            SELECT 1 FROM reminder_queue q WHERE (q.task_id,q.anchor,q.minutes)=(d.task_id,d.anchor,d.minutes))",[])?;
        if let Some((id, expected_due)) = snooze {
            if tx.execute("UPDATE reminder_queue SET due=?1,sent=NULL WHERE id=?2 AND due=?3 AND sent IS NOT NULL",params![now+600,id,expected_due])?==1{cancel.push(id);}
        }
        let ready = {
            let mut q=tx.prepare("SELECT q.id,t.title,q.anchor,q.due,NOT EXISTS(SELECT 1 FROM time_blocks WHERE task_id=q.task_id)
            FROM reminder_queue q JOIN tasks t ON t.id=q.task_id
            WHERE q.sent IS NULL AND q.due<=? ORDER BY q.due,q.id LIMIT 20")?;
            let rows = q.query_map([now], |r| {
                Ok(Alert {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    anchor: r.get(2)?,
                    due: r.get(3)?,
                    deadline: r.get(4)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let next = tx.query_row(
            "SELECT MIN(due) FROM reminder_queue WHERE sent IS NULL AND due>?",
            [now],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(Schedule {
            cancel,
            ready,
            next,
        })
    }

    pub fn acknowledge_reminders(
        &mut self,
        posted: &[Alert],
        now: i64,
    ) -> StoreResult<Option<i64>> {
        let tx = self.0.transaction()?;
        for event in posted {
            tx.execute(
                "UPDATE reminder_queue SET sent=? WHERE id=? AND due=? AND sent IS NULL",
                params![now, event.id, event.due],
            )?;
        }
        let next = tx.query_row(
            "SELECT MIN(due) FROM reminder_queue WHERE sent IS NULL",
            [],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(next)
    }
}
