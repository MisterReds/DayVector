//! Receipts survive process death. Undo and reapply are local operations only.
//! A group action must never hide a subsequent edit, added child or a draft.
use super::{Hash, Store, ERR, R};
use crate::StoreResult;
use ring::digest::{Context, SHA256};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::HashSet;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Receipt {
    pub id: i64,
    pub created: i64,
    pub source: String,
    pub added: usize,
    pub existing: usize,
    pub skipped: usize,
    pub in_trash: bool,
}
const CHANGED:&str="После переноса изменились задачи, подзадачи или черновики. Групповое действие отменено. Изменений нет.";
const STALE: &str = "Этот перенос уже изменился. Открой историю заново.";
pub const RECEIPTS_PER_PAGE: usize = 20;

pub(super) fn matching(tx: &Connection, hash: &Hash) -> StoreResult<Option<Receipt>> {
    Ok(tx
        .query_row(
            "SELECT id,created,source,added,existing,skipped,in_trash FROM task_import_runs r
         WHERE fingerprint=? AND (SELECT COUNT(*) FROM task_import_members WHERE run=r.id)=r.added
         ORDER BY id DESC LIMIT 1",
            [hash],
            receipt,
        )
        .optional()?)
}
fn initial(tx: &Connection, id: &str) -> StoreResult<Hash> {
    // The importer writes at most one block and no checklist/mod fields.
    let mut q=tx.prepare_cached("SELECT t.id,t.parent_id,t.title,t.body_md,t.done,t.deadline_utc,l.project,l.tags,b.id,b.start_utc,b.end_utc
        FROM tasks t LEFT JOIN task_labels l ON t.id=l.task_id LEFT JOIN time_blocks b ON t.id=b.task_id
        WHERE t.id=? ORDER BY b.rowid")?;
    let mut cursor = q.query([id])?;
    let mut digest = Context::new(&SHA256);
    let mut count = 0;
    while let Some(row) = cursor.next()? {
        count += 1;
        for i in 0..11 {
            use rusqlite::types::ValueRef::*;
            match row.get_ref(i)? {
                Null => digest.update(&[0]),
                Integer(n) => {
                    digest.update(&[1]);
                    digest.update(&n.to_le_bytes());
                }
                Text(v) => {
                    digest.update(&[2]);
                    digest.update(&(v.len() as u64).to_le_bytes());
                    digest.update(v);
                }
                _ => return Err(ERR.into()),
            }
        }
    }
    if count != 1 {
        return Err(CHANGED.into());
    }
    Ok(digest.finish().as_ref().try_into().map_err(|_| ERR)?)
}
pub(super) fn record(
    tx: &Connection,
    receipt: &Receipt,
    hash: &Hash,
    new: &[(String, bool)],
) -> StoreResult<i64> {
    tx.execute("INSERT INTO task_import_runs(created,source,fingerprint,added,existing,skipped) VALUES(?,?,?,?,?,?)",params![receipt.created,receipt.source,hash,receipt.added,receipt.existing,receipt.skipped])?;
    let run = tx.last_insert_rowid();
    let mut q = tx.prepare_cached(
        "INSERT INTO task_import_members(task_id,run,initial,root) VALUES(?,?,?,?)",
    )?;
    for (id, root) in new {
        let stamp = initial(tx, id)?;
        q.execute(params![id, run, stamp, *root])?;
    }
    let stored: usize = tx.query_row(
        "SELECT COUNT(*) FROM task_import_members m JOIN tasks t ON m.task_id=t.id WHERE m.run=?",
        [run],
        |row| row.get(0),
    )?;
    if stored != receipt.added {
        return Err(ERR.into());
    }
    Ok(run)
}
fn receipt(r: &rusqlite::Row<'_>) -> rusqlite::Result<Receipt> {
    Ok(Receipt {
        id: r.get(0)?,
        created: r.get(1)?,
        source: r.get(2)?,
        added: r.get(3)?,
        existing: r.get(4)?,
        skipped: r.get(5)?,
        in_trash: r.get(6)?,
    })
}
impl super::Batch {
    pub fn receipt(&self, store: &Store) -> StoreResult<Option<Receipt>> {
        matching(&store.0, &self.fingerprint)
    }
}
impl Store {
    pub fn import_receipt(&self, id: i64) -> StoreResult<Option<Receipt>> {
        Ok(self.0.query_row("SELECT id,created,source,added,existing,skipped,in_trash FROM task_import_runs WHERE id=?",[id],receipt).optional()?)
    }
    pub fn imported_ids(&self, id: i64) -> StoreResult<HashSet<String>> {
        let mut q = self
            .0
            .prepare("SELECT task_id FROM task_import_members WHERE run=?")?;
        let rows = q.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn recent_imports(&self) -> StoreResult<Vec<Receipt>> {
        self.imports_from(0)
    }
    pub fn import_count(&self) -> StoreResult<usize> {
        Ok(self
            .0
            .query_row("SELECT COUNT(*) FROM task_import_runs", [], |r| r.get(0))?)
    }
    pub fn imports_from(&self, offset: usize) -> StoreResult<Vec<Receipt>> {
        let mut q = self.0.prepare(
            "SELECT id,created,source,added,existing,skipped,in_trash
             FROM task_import_runs ORDER BY id DESC LIMIT ? OFFSET ?",
        )?;
        let rows = q.query_map([RECEIPTS_PER_PAGE, offset], receipt)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn set_import_trash(&mut self, report: &Receipt) -> R<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ERR)?;
        let current: (bool, usize) = tx
            .query_row(
                "SELECT in_trash,added FROM task_import_runs WHERE id=? AND created=?",
                params![report.id, report.created],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| STALE)?;
        if current != (report.in_trash, report.added) {
            return Err(STALE);
        }
        let hidden = {
            let mut q = tx.prepare("SELECT id FROM hidden_tasks").map_err(|_| ERR)?;
            let rows = q
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|_| ERR)?;
            rows.collect::<rusqlite::Result<HashSet<_>>>()
                .map_err(|_| ERR)?
        };
        let mut roots = Vec::new();
        let mut count = 0;
        {
            let mut q=tx.prepare("SELECT m.task_id,m.root,m.initial,EXISTS(SELECT 1 FROM local_trash WHERE task_id=m.task_id),
                EXISTS(SELECT 1 FROM editor_drafts WHERE slot='edit:'||m.task_id OR slot='child:'||m.task_id),
                EXISTS(SELECT 1 FROM task_reminders WHERE task_id=m.task_id),
                EXISTS(SELECT 1 FROM checklist_items WHERE task_id=m.task_id),
                EXISTS(SELECT 1 FROM local_mod_values WHERE task_id=m.task_id),
                EXISTS(SELECT 1 FROM tasks c WHERE c.parent_id=m.task_id AND NOT EXISTS(
                    SELECT 1 FROM task_import_members x WHERE x.run=m.run AND x.task_id=c.id)),
                (SELECT t.parent_id FROM tasks t WHERE t.id=m.task_id)
                FROM task_import_members m WHERE m.run=?").map_err(|_|ERR)?;
            let mut rows = q.query([report.id]).map_err(|_| ERR)?;
            while let Some(row) = rows.next().map_err(|_| ERR)? {
                let id: String = row.get(0).map_err(|_| ERR)?;
                let root: bool = row.get(1).map_err(|_| ERR)?;
                let saved: Hash = row.get(2).map_err(|_| ERR)?;
                let trashed: bool = row.get(3).map_err(|_| ERR)?;
                if hidden.contains(&id) != report.in_trash
                    || trashed != (report.in_trash && root)
                    || (4..=8).any(|i| row.get::<_, bool>(i).unwrap_or(true))
                    || (root
                        && row
                            .get::<_, Option<String>>(9)
                            .map_err(|_| ERR)?
                            .is_some_and(|p| hidden.contains(&p)))
                    || initial(&tx, &id).map_err(|_| CHANGED)? != saved
                {
                    return Err(CHANGED);
                }
                count += 1;
                if root {
                    roots.push(id);
                }
            }
        }
        if count != report.added || roots.is_empty() {
            return Err(CHANGED);
        }
        let sql = if report.in_trash {
            "DELETE FROM local_trash WHERE task_id=?"
        } else {
            "INSERT INTO local_trash(task_id) VALUES(?)"
        };
        for id in roots {
            if tx
                .prepare_cached(sql)
                .map_err(|_| ERR)?
                .execute([&id])
                .map_err(|_| ERR)?
                != 1
            {
                return Err(CHANGED);
            }
        }
        tx.execute(
            "UPDATE task_import_runs SET in_trash=1-in_trash WHERE id=?",
            [report.id],
        )
        .map_err(|_| ERR)?;
        tx.commit().map_err(|_| ERR)
    }
}
