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
