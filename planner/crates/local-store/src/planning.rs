use super::{Store, StoreResult};
use planner_domain::{TimeBlock, TimeSpan};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Labels {
    pub project: String,
    pub tags: Vec<String>,
}
impl Labels {
    pub fn parse(project: &str, tags: &str) -> StoreResult<Self> {
        let project = project.trim();
        if project.chars().count() > 60 || project.chars().any(char::is_control) {
            return Err("Название проекта — до 60 символов.".into());
        }
        let mut result = Self {
            project: project.into(),
            tags: Vec::new(),
        };
        for raw in tags.split(',') {
            let tag = raw.trim().trim_start_matches('#').trim();
            if tag.is_empty() {
                continue;
            }
            if tag.chars().count() > 32 || tag.chars().any(char::is_control) {
                return Err("Тег — до 32 символов.".into());
            }
            if !result
                .tags
                .iter()
                .any(|v| v.to_lowercase() == tag.to_lowercase())
            {
                result.tags.push(tag.to_owned());
            }
        }
        if result.tags.len() > 12 {
            return Err("Укажи не более 12 тегов.".into());
        }
        Ok(result)
    }
    pub(super) fn write(&self, db: &Connection, id: &str) -> StoreResult<()> {
        let normalized = Self::parse(&self.project, &self.tags.join(","))?;
        if normalized != *self {
            return Err("Проверь проект и теги.".into());
        }
        if self.project.is_empty() && self.tags.is_empty() {
            db.execute("DELETE FROM task_labels WHERE task_id=?", [id])?;
        } else {
            db.execute(
                "INSERT OR REPLACE INTO task_labels VALUES(?,?,?)",
                params![id, self.project, self.tags.join(", ")],
            )?;
        }
        Ok(())
    }
}

pub struct PlanningEdit<'a> {
    pub expected: &'a [TimeBlock],
    // Keep the position of a cleared field to preserve the other blocks' IDs.
    pub additional: Vec<Option<TimeSpan>>,
    pub labels: Labels,
}
pub(super) fn blocks(db: &Connection, id: &str) -> StoreResult<Vec<TimeBlock>> {
    let mut stmt =
        db.prepare("SELECT id,start_utc,end_utc FROM time_blocks WHERE task_id=? ORDER BY rowid")?;
    let rows = stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))?;
    rows.map(|r| {
        let (key, start, end) = r?;
        Ok(TimeBlock {
            id: key,
            task_id: id.into(),
            span: TimeSpan::new(start, end)?,
        })
    })
    .collect()
}
impl Store {
    pub fn task_blocks(&self, id: &str) -> StoreResult<Vec<TimeBlock>> {
        blocks(&self.0, id)
    }
    pub fn labels(&self) -> StoreResult<HashMap<String, Labels>> {
        let mut q = self
            .0
            .prepare("SELECT task_id,project,tags FROM task_labels")?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|r| {
            let (id, p, t) = r?;
            Ok((id, Labels::parse(&p, &t)?))
        })
        .collect()
    }
}
impl PlanningEdit<'_> {
    pub(super) fn apply(self, db: &Connection, id: &str) -> StoreResult<()> {
        if self.additional.len() > 15 || self.additional.len() + 1 < self.expected.len() {
            return Err("В задаче допускается до 16 блоков. Проверь расписание.".into());
        }
        self.labels.write(db, id)?;
        for (index, span) in self.additional.into_iter().enumerate() {
            match (self.expected.get(index + 1), span) {
                (Some(b), Some(s)) => {
                    db.execute(
                        "UPDATE time_blocks SET start_utc=?,end_utc=? WHERE id=? AND task_id=?",
                        params![s.start_utc(), s.end_utc(), b.id, id],
                    )?;
                }
                (Some(b), None) => {
                    db.execute(
                        "DELETE FROM time_blocks WHERE id=? AND task_id=?",
                        params![b.id, id],
                    )?;
                }
                (None, Some(s)) => {
                    db.execute(
                        "INSERT INTO time_blocks VALUES(?,?,?,?)",
                        params![Uuid::new_v4().to_string(), id, s.start_utc(), s.end_utc()],
                    )?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Store {
    /// Independent occurrences use the normal card path, including the sync queue.
    /// Each flag corresponds to an extra form row, including cleared ones.
    pub fn commit_series(
        &mut self,
        draft: planner_domain::CardDraft,
        expected: Option<&planner_domain::TaskPlan>,
        slot: Option<&str>,
        edit: PlanningEdit<'_>,
        separate: &[bool],
    ) -> StoreResult<planner_domain::TaskPlan> {
        self.commit_series_with_reminder(draft, expected, slot, edit, separate, None)
    }

    pub fn commit_series_with_reminder(
        &mut self,
        draft: planner_domain::CardDraft,
        expected: Option<&planner_domain::TaskPlan>,
        slot: Option<&str>,
        mut edit: PlanningEdit<'_>,
        separate: &[bool],
        reminder: Option<super::reminders::Edit>,
    ) -> StoreResult<planner_domain::TaskPlan> {
        use planner_domain::{CardDraft, ChecklistDraft, Title};
        if separate.len() != edit.additional.len() || separate.len() > 15 {
            return Err("Проверь число повторов.".into());
        }
        let mut copies = Vec::new();
        for (i, flag) in separate.iter().enumerate() {
            if !flag {
                continue;
            }
            if i + 1 < edit.expected.len() {
                return Err("Сохранённый блок нельзя превратить в повтор.".into());
            }
            if let Some(span) = edit.additional[i].take() {
                copies.push(span);
            }
        }
        if copies.is_empty() {
            let tx = self.0.transaction()?;
            let saved = Self::write_card(&tx, draft, expected, slot, Some(edit))?;
            if let Some(edit) = reminder {
                super::reminders::write(&tx, &saved.task.id, edit)?;
            }
            tx.commit()?;
            return Ok(saved);
        }
        let mut starts = std::collections::HashSet::new();
        starts.insert(
            draft
                .block
                .ok_or("Для повторов нужен первый блок.")?
                .start_utc(),
        );
        starts.extend(edit.additional.iter().flatten().map(|s| s.start_utc()));
        if copies.iter().any(|s| !starts.insert(s.start_utc())) {
            return Err(
                "Совпадает время начала повторов. Измени время или убери лишний повтор.".into(),
            );
        }
        let labels = edit.labels.clone();
        let tx = self.0.transaction()?;
        let saved = Self::write_card(&tx, draft, expected, slot, Some(edit))?;
        if let Some(edit) = reminder {
            super::reminders::write(&tx, &saved.task.id, edit)?;
        }
        for span in copies {
            let copy = CardDraft {
                id: None,
                title: Title::parse(&saved.task.title)?,
                body_md: saved.task.body_md.clone(),
                parent_id: saved.task.parent_id.clone(),
                done: false,
                deadline_utc: None,
                block: Some(span),
                checklist: saved
                    .checklist
                    .iter()
                    .map(|item| {
                        Ok(ChecklistDraft {
                            id: None,
                            title: Title::parse(&item.title)?,
                            done: false,
                        })
                    })
                    .collect::<StoreResult<Vec<_>>>()?,
            };
            let added = Self::write_card(
                &tx,
                copy,
                None,
                None,
                Some(PlanningEdit {
                    expected: &[],
                    additional: vec![],
                    labels: labels.clone(),
                }),
            )?;
            if let Some(edit) = reminder {
                super::reminders::write(
                    &tx,
                    &added.task.id,
                    super::reminders::Edit {
                        before: None,
                        after: edit.after,
                    },
                )?;
            }
        }
        tx.commit()?;
        Ok(saved)
    }
}

impl Store {
    /// One lookup for the entire list, including identical titles in a series.
    pub fn schedule_summary(&self) -> StoreResult<HashMap<String, (i64, usize)>> {
        let mut query = self
            .0
            .prepare("SELECT task_id,MIN(start_utc),COUNT(*) FROM time_blocks GROUP BY task_id")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

impl Store {
    /// Return open, visible deadlines in the requested local-day range.
    pub fn deadlines(&self, span: TimeSpan) -> StoreResult<Vec<(String, i64)>> {
        let mut q=self.0.prepare("SELECT id,deadline_utc FROM tasks WHERE NOT done AND deadline_utc>=? AND deadline_utc<? AND id NOT IN hidden_tasks ORDER BY deadline_utc,rowid")?;
        let rows = q.query_map(params![span.start_utc(), span.end_utc()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
impl Store {
    pub fn task_deadlines(&self) -> StoreResult<HashMap<String, i64>> {
        let mut q = self
            .0
            .prepare("SELECT id,deadline_utc FROM tasks WHERE deadline_utc IS NOT NULL")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Read only what the first screen can show. Long descriptions, tags and
/// off-screen checklists must not determine the cost of opening a small day.
#[derive(Debug)]
pub struct AgendaLine {
    pub title: String,
    pub done: bool,
    pub deadline: Option<i64>,
    pub project: String,
    pub checked: usize,
    pub total: usize,
}
impl Store {
    pub fn agenda_line(&self, id: &str) -> StoreResult<Option<AgendaLine>> {
        use rusqlite::OptionalExtension;
        Ok(self.0.prepare_cached("SELECT t.title,t.done,t.deadline_utc,COALESCE(l.project,''),
                (SELECT COUNT(*) FROM checklist_items WHERE task_id=t.id AND done),
                (SELECT COUNT(*) FROM checklist_items WHERE task_id=t.id)
            FROM tasks t LEFT JOIN task_labels l ON t.id=l.task_id WHERE t.id=?1 AND t.id NOT IN hidden_tasks")?
            .query_row([id], |r| Ok(AgendaLine {
                title:r.get(0)?,done:r.get(1)?,deadline:r.get(2)?,project:r.get(3)?,checked:r.get(4)?,total:r.get(5)?,
            })).optional()?)
    }
    pub fn done_in_window(&self, day: TimeSpan) -> StoreResult<usize> {
        Ok(self.0.query_row(
            "SELECT COUNT(DISTINCT b.task_id) FROM time_blocks b JOIN tasks t ON b.task_id=t.id
            WHERE b.start_utc<?2 AND b.end_utc>?1 AND t.done=1 AND t.id NOT IN hidden_tasks",
            params![day.start_utc(), day.end_utc()],
            |r| r.get(0),
        )?)
    }
    /// Count all missed deadlines, but don't duplicate scheduled rows in the
    /// preview. The full list behind the count still includes those tasks.
    pub fn missed_summary(
        &self,
        now: i64,
        day: TimeSpan,
    ) -> StoreResult<(usize, Vec<(String, i64)>)> {
        let n=self.0.query_row("SELECT COUNT(*) FROM tasks t WHERE t.done=0 AND t.deadline_utc<?1 AND t.id NOT IN hidden_tasks",[now],|r|r.get::<_,usize>(0))?;
        if n == 0 {
            return Ok((n, vec![]));
        }
        let mut q=self.0.prepare("SELECT t.id,t.deadline_utc FROM tasks t
            WHERE t.done=0 AND t.deadline_utc<?1 AND t.id NOT IN hidden_tasks
            AND NOT EXISTS(SELECT 1 FROM time_blocks b WHERE b.task_id=t.id AND b.start_utc<?3 AND b.end_utc>?2)
            ORDER BY t.deadline_utc DESC,t.rowid DESC LIMIT 4")?;
        let rows = q.query_map(params![now, day.start_utc(), day.end_utc()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok((n, rows.collect::<rusqlite::Result<_>>()?))
    }
}
