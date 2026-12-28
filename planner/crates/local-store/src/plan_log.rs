//! Local receipts join a sealed chat turn to an atomic planner operation by
//! random UUID. Never write task descriptions, model output or tokens here.
use super::{planning, read_plan, subtask_update, sync, Store, StoreResult};
use planner_domain::TimeSpan;
use ring::digest::{Context, SHA256};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;
const STALE: &str =
    "После применения плана задачи или черновики изменились. Отмена остановлена. Данные сохранены.";
const TAKEN: &str = "Прежнее время уже занято. Освободи его или измени расписание вручную.";
const CLOSED: &str = "Это предложение уже закрыто.";
const NOT_FOUND: &str = "Нет данных для отмены. План не изменён.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanDecision {
    Pending,
    Accepted(u16),
    Reverted(u16),
    Rejected,
    Closed,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Step {
    Created {
        task: String,
    },
    State {
        task: String,
        done: bool,
        deadline: Option<i64>,
    },
    Block {
        task: String,
        block: String,
        before: Option<(i64, i64)>,
    },
}
impl Step {
    pub(super) fn created(task: String) -> Self {
        Self::Created { task }
    }
    pub(super) fn block(task: &str, block: &str, old: Option<TimeSpan>) -> Self {
        Self::Block {
            task: task.to_owned(),
            block: block.to_owned(),
            before: old.map(|s| (s.start_utc(), s.end_utc())),
        }
    }
    fn task(&self) -> &str {
        match self {
            Self::Created { task } | Self::State { task, .. } | Self::Block { task, .. } => task,
        }
    }
}

pub(super) fn reserve(tx: &Connection, id: Uuid) -> StoreResult<()> {
    if tx.execute(
        "INSERT OR IGNORE INTO assistant_receipts(id) VALUES(?)",
        [id.to_string()],
    )? != 1
    {
        return Err(CLOSED.into());
    }
    Ok(())
}
pub(super) fn has_draft(tx: &Connection, id: &str) -> StoreResult<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM editor_drafts WHERE slot IN ('edit:'||?1,'child:'||?1))",
        [id],
        |r| r.get(0),
    )?)
}

// Similar to a compare-and-swap. Hash the complete affected card, plus the
// edges that could otherwise let a group operation hide later edits or children.
fn stamp(db: &Connection, id: &str) -> StoreResult<[u8; 32]> {
    if has_draft(db, id)?
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=? AND id NOT IN hidden_tasks)",
            [id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(STALE.into());
    }
    let mut digest = Context::new(&SHA256);
    for query in [
        "SELECT id,parent_id,title,body_md,done,deadline_utc FROM tasks WHERE id=?",
        "SELECT id,start_utc,end_utc FROM time_blocks WHERE task_id=? ORDER BY id",
        "SELECT id,title,done,position FROM checklist_items WHERE task_id=? ORDER BY id",
        "SELECT project,tags FROM task_labels WHERE task_id=?",
        "SELECT mod_id,field_key,value_json FROM local_mod_values WHERE task_id=? ORDER BY mod_id,field_key",
        "SELECT minutes FROM task_reminders WHERE task_id=?",
        "SELECT id FROM tasks WHERE parent_id=? ORDER BY id",
    ]{
        digest.update(&[0xfc]);
        let mut st=db.prepare_cached(query)?;
        let cols=st.column_count();
        let mut rows=st.query([id])?;
        while let Some(row)=rows.next()?{
            digest.update(&[0xfd]);
            for i in 0..cols{
                use rusqlite::types::ValueRef::*;
                match row.get_ref(i)?{
                    Null=>digest.update(&[0]),
                    Integer(n)=>{digest.update(&[1]);digest.update(&n.to_be_bytes())}
                    Text(s)=>{digest.update(&[2]);digest.update(&(s.len() as u64).to_be_bytes());digest.update(s)}
                    _=>return Err(STALE.into())
                }
            }
        }
    }
    Ok(digest.finish().as_ref().try_into()?)
}

#[derive(Serialize, Deserialize)]
struct Undo {
    steps: Vec<Step>,
    stamps: BTreeMap<String, [u8; 32]>,
}

pub(super) fn record(tx: &Connection, id: Uuid, mask: u16, steps: Vec<Step>) -> StoreResult<()> {
    if steps.len() != mask.count_ones() as usize {
        return Err(NOT_FOUND.into());
    }
    let mut stamps = BTreeMap::new();
    for step in &steps {
        if !stamps.contains_key(step.task()) {
            stamps.insert(step.task().to_owned(), stamp(tx, step.task())?);
        }
    }
    let raw = serde_json::to_vec(&Undo { steps, stamps })?;
    tx.execute(
        "INSERT INTO assistant_decisions(id,selected,undo) VALUES(?,?,?)",
        params![id.to_string(), mask, raw],
    )?;
    Ok(())
}
impl Store {
    pub fn plan_decision(&self, id: Uuid) -> StoreResult<PlanDecision> {
        use PlanDecision::*;
        let decision=self.0.query_row(
            "SELECT d.selected,d.reverted FROM assistant_receipts r LEFT JOIN assistant_decisions d ON d.id=r.id WHERE r.id=?",
            [id.to_string()],|r|{
                Ok(match r.get::<_,Option<u16>>(0)?{
                    None=>Closed,
                    Some(0)=>Rejected,
                    Some(bits) if r.get::<_,bool>(1)?=>Reverted(bits),
                    Some(bits)=>Accepted(bits),
                })
            }).optional()?;
        Ok(decision.unwrap_or(Pending))
    }
    pub fn reject_plan(&mut self, id: Uuid) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        reserve(&tx, id)?;
        tx.execute(
            "INSERT INTO assistant_decisions(id,selected) VALUES(?,0)",
            [id.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn undo_plan(&mut self, id: Uuid, expected_mask: u16) -> StoreResult<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw:Vec<u8>=tx.query_row("SELECT undo FROM assistant_decisions WHERE id=? AND selected=? AND reverted=0 AND undo IS NOT NULL",params![id.to_string(),expected_mask],|r|r.get(0)).optional()?.ok_or(NOT_FOUND)?;
        let Undo { steps, stamps } = serde_json::from_slice(&raw)?;
        if steps.len() != expected_mask.count_ones() as usize
            || steps.is_empty()
            || steps.iter().any(|s| !stamps.contains_key(s.task()))
        {
            return Err(NOT_FOUND.into());
        }
        for (task, saved) in &stamps {
            if stamp(&tx, task)? != *saved {
                return Err(STALE.into());
            }
        }
        let mut releasing = HashSet::new();
        for step in &steps {
            match step {
                Step::Created { task } => {
                    for b in planning::blocks(&tx, task)? {
                        releasing.insert(b.id);
                    }
                }
                Step::State { .. } => {}
                Step::Block { block, .. } => {
                    releasing.insert(block.to_owned());
                }
            }
        }
        // Check every original slot before mutating anything. Swaps are valid.
        for step in &steps {
            if let Step::Block {
                before: Some((start, end)),
                ..
            } = step
            {
                let mut q=tx.prepare_cached("SELECT id FROM time_blocks WHERE start_utc<? AND end_utc>? AND task_id NOT IN hidden_tasks")?;
                for row in q.query_map(params![end, start], |r| r.get::<_, String>(0))? {
                    if !releasing.contains(&row?) {
                        return Err(TAKEN.into());
                    }
                }
            }
        }
        let exchange = sync::is_enabled(&tx)?;
        let mut sync_before = BTreeMap::new();
        for step in steps {
            let task = step.task();
            if exchange && !matches!(step, Step::Created { .. }) && !sync_before.contains_key(task)
            {
                sync_before.insert(
                    task.to_owned(),
                    (read_plan(&tx, task)?, planning::blocks(&tx, task)?),
                );
            }
            match step {
                Step::State {
                    task,
                    done,
                    deadline,
                } => {
                    if tx.execute(
                        "UPDATE tasks SET done=?, deadline_utc=? WHERE id=?",
                        params![done, deadline, task],
                    )? != 1
                    {
                        return Err(STALE.into());
                    }
                }
                // The server protocol has no trash. Keep these tasks recoverable
                // and preserve all queued operations, exactly like manual trash.
                Step::Created { task } => {
                    tx.execute("INSERT INTO local_trash(task_id) VALUES(?)", [task])?;
                }
                Step::Block {
                    task,
                    block,
                    before,
                } => {
                    let changed = match before {
                        Some((start, end)) => tx.execute(
                            "UPDATE time_blocks SET start_utc=?,end_utc=? WHERE task_id=? AND id=?",
                            params![start, end, task, block],
                        )?,
                        None => tx.execute(
                            "DELETE FROM time_blocks WHERE task_id=? AND id=?",
                            params![task, block],
                        )?,
                    };
                    if changed != 1 {
                        return Err(STALE.into());
                    }
                }
            }
        }
        for (task, (old, blocks)) in sync_before {
            let after = read_plan(&tx, &task)?;
            if old.task.parent_id.is_some() {
                subtask_update::enqueue(&tx, &after)?;
            } else {
                sync::queue_changes(&tx, Some(&old), &after, &blocks)?;
            }
        }
        if tx.execute("UPDATE assistant_decisions SET reverted=1,undo=NULL WHERE id=? AND selected=? AND reverted=0",params![id.to_string(),expected_mask])?!=1{
            return Err(STALE.into())
        }
        tx.commit()?;
        Ok(())
    }
}
