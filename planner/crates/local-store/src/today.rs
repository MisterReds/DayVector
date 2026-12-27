//! A bounded query for the active item or the next commitment of the local day.
//! Select across the whole day, independently of the currently visible page.
use crate::{Store, StoreResult};
use planner_domain::TimeSpan;
use rusqlite::{params, OptionalExtension};

#[derive(Debug, PartialEq, Eq)]
pub struct DayItem {
    pub id: String,
    pub title: String,
    pub at: i64,
    /// None for a deadline, including deadlines before the first planned block.
    pub ends: Option<i64>,
}
impl Store {
    pub fn day_item(&self, day: TimeSpan, now: i64) -> StoreResult<Option<DayItem>> {
        if !(day.start_utc()..day.end_utc()).contains(&now) {
            return Ok(None);
        }
        // When blocks overlap, the one that ends first is the most pressing.
        // At a boundary the old block has already ended. Ties between a new
        // block and a deadline are resolved in favour of work starting now.
        let mut q = self.0.prepare_cached(
            "SELECT id,title,at,until FROM (
                 SELECT t.id,t.title,b.start_utc AS at,b.end_utc AS until,
                        b.start_utc<=?1 AS active,
                        CASE WHEN b.start_utc<=?1 THEN b.end_utc ELSE b.start_utc END AS sort_at
                 FROM time_blocks b JOIN tasks t ON t.id=b.task_id
                 WHERE NOT t.done AND t.id NOT IN hidden_tasks AND b.start_utc<?2 AND b.end_utc>?1
                 UNION ALL
                 SELECT t.id,t.title,t.deadline_utc,NULL,0,t.deadline_utc
                 FROM tasks t WHERE NOT t.done AND t.id NOT IN hidden_tasks
                    AND t.deadline_utc>=?1 AND t.deadline_utc<?2
             ) ORDER BY active DESC,sort_at,until IS NULL,at DESC,id LIMIT 1",
        )?;
        Ok(q.query_row(params![now, day.end_utc()], |r| {
            Ok(DayItem {
                id: r.get(0)?,
                title: r.get(1)?,
                at: r.get(2)?,
                ends: r.get(3)?,
            })
        })
        .optional()?)
    }
}
