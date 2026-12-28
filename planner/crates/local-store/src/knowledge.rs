use super::{Store, StoreResult};
use rusqlite::{params, Row};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryText {
    pub kind: String,
    pub title: String,
    pub body: String,
}

impl EntryText {
    pub(crate) fn validate(&self) -> StoreResult<()> {
        if !matches!(self.kind.as_str(), "note" | "goal" | "rule") {
            return Err("Проверь тип записи.".into());
        }
        if self.title.trim().is_empty()
            || self.title.chars().count() > 120
            || self.title.chars().any(char::is_control)
        {
            return Err("Введи название в одну строку до 120 символов.".into());
        }
        if self.body.trim().is_empty()
            || self.body.contains('\0')
            || self.body.chars().count() > 16000
        {
            return Err("Введи текст от 1 до 16 000 символов.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub revision: i64,
    pub content: EntryText,
    pub allowed: bool,
    pub archived: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryFilter {
    Active,
    Allowed,
    Archive,
}

fn read(r: &Row<'_>) -> rusqlite::Result<Entry> {
    Ok(Entry {
        id: r.get(0)?,
        revision: r.get(1)?,
        content: EntryText {
            kind: r.get(2)?,
            title: r.get(3)?,
            body: r.get(4)?,
        },
        allowed: r.get(5)?,
        archived: r.get(6)?,
    })
}

impl Store {
    /// Scope previously generated replies to the current set of shared notes.
    /// The list never leaves the device. No body or title is read here.
    pub fn shared_note_revisions(&self) -> StoreResult<Vec<(String, i64)>> {
        let mut q = self.0.prepare(
            "SELECT id,revision FROM knowledge WHERE allowed AND NOT archived ORDER BY id",
        )?;
        let rows = q.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn entries(&self, filter: EntryFilter, query: &str) -> StoreResult<Vec<Entry>> {
        let mut q=self.0.prepare("SELECT id,revision,kind,title,body,allowed,archived FROM knowledge WHERE archived=?1 AND (?2=0 OR allowed=1) ORDER BY rowid DESC")?;
        let query = query.trim().to_lowercase();
        let mut result = Vec::new();
        for row in q.query_map(
            params![
                filter == EntryFilter::Archive,
                filter == EntryFilter::Allowed
            ],
            read,
        )? {
            let e = row?;
            if query.is_empty()
                || e.content.title.to_lowercase().contains(&query)
                || e.content.body.to_lowercase().contains(&query)
            {
                result.push(e);
            }
        }
        Ok(result)
    }

    pub fn entry(&self, id: &str) -> StoreResult<Entry> {
        Ok(self.0.query_row(
            "SELECT id,revision,kind,title,body,allowed,archived FROM knowledge WHERE id=?",
            [id],
            read,
        )?)
    }

    pub fn save_entry(
        &mut self,
        previous: Option<&Entry>,
        content: &EntryText,
        allowed: bool,
        archived: bool,
    ) -> StoreResult<String> {
        content.validate()?;
        let id = previous
            .map(|e| e.id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let allowed = allowed && !archived && !previous.is_some_and(|e| e.archived);
        let tx = self.0.transaction()?;
        if let Some(old) = previous {
            if tx.execute("UPDATE knowledge SET revision=revision+1,kind=?,title=?,body=?,allowed=?,archived=? WHERE id=? AND revision=?",params![content.kind,content.title.trim(),content.body,allowed,archived,id,old.revision])?!=1{
                return Err("Запись уже изменилась. Открой её заново.".into());
            }
        } else {
            tx.execute("INSERT INTO knowledge(id,revision,kind,title,body,allowed,archived) VALUES(?,1,?,?,?,?,?)",params![id,content.kind,content.title.trim(),content.body,allowed,archived])?;
        }
        let slot = format!("knowledge:{}", previous.map_or("new", |e| e.id.as_str()));
        tx.execute("DELETE FROM editor_drafts WHERE slot=?", [slot])?;
        tx.commit()?;
        Ok(id)
    }
}
