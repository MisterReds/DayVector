//! Projections for the task list and editor. Only a non-empty query scans
//! descriptions and checklists. Neither is retained for off-screen cards.
use super::{Labels, Store, StoreResult};
use rusqlite::OptionalExtension;
use std::collections::HashMap;

#[derive(Debug, PartialEq, Eq)]
pub enum ListHit {
    Title,
    Checklist { item: String, done: bool },
    Label,
    Note(String),
}

#[derive(Debug)]
pub struct ListTask {
    pub id: String,
    pub title: String,
    pub done: bool,
    pub parent_id: Option<String>,
    pub deadline: Option<i64>,
    pub labels: Option<Labels>,
    pub hit: Option<ListHit>,
}

#[derive(Default, Debug)]
pub struct ChildPreview {
    pub rows: Vec<(String, String, bool)>,
    pub total: usize,
    pub done: usize,
}

// SQLite's lower() does not implement Cyrillic case folding. Fold the search
// text only. Keep original labels and spelling in stored and displayed data.
fn folded(s: &str) -> String {
    let lower = s.to_lowercase();
    if lower.contains('ё') {
        lower.replace('ё', "е")
    } else {
        lower
    }
}

fn note_hit(body: &str, query: &str) -> Option<ListHit> {
    let text = folded(body);
    let start = text.find(query)?;
    // One source character can produce several lower-case characters (İ).
    let mut before = text[..start].chars().count();
    let hit = body
        .chars()
        .take_while(|c| {
            let n = c.to_lowercase().count();
            if before < n {
                return false;
            }
            before -= n;
            true
        })
        .count();
    let mut skip = hit.saturating_sub(22);
    if skip > 0 {
        // Trim stray separators only in the cropped prefix, never in the match.
        skip += body
            .chars()
            .skip(skip)
            .take(hit - skip)
            .take_while(|c| c.is_whitespace() || ".,:;!?…".contains(*c))
            .count();
    }
    let mut chars = body.chars().skip(skip);
    let snippet: String = chars.by_ref().take(80).collect();
    let mut snippet = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    if skip != 0 {
        snippet.insert(0, '…');
    }
    if chars.next().is_some() {
        snippet.push('…');
    }
    Some(ListHit::Note(snippet))
}

impl Store {
    /// Return visible rows in creation order. Non-matching parents are needed
    /// for child context, even for a search result containing just one child.
    pub fn list_tasks(&self, search: &str) -> StoreResult<Vec<ListTask>> {
        let query = folded(search.trim());
        let mut hits = if query.is_empty() {
            HashMap::new()
        } else {
            self.checklist_hits(&query)?
        };
        let mut stmt = self.0.prepare(
            "SELECT t.id,t.title,t.done,t.parent_id,t.deadline_utc,l.project,l.tags,
                    CASE WHEN ?1 THEN t.body_md END
             FROM tasks t LEFT JOIN task_labels l ON l.task_id=t.id
             WHERE t.id NOT IN hidden_tasks ORDER BY t.rowid",
        )?;
        let mut rows = stmt.query([!query.is_empty()])?;
        let mut tasks = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let title: String = row.get(1)?;
            let labels = match row.get::<_, Option<String>>(5)? {
                None => None,
                Some(project) => Some(Labels::parse(&project, row.get_ref(6)?.as_str()?)?),
            };
            let hit = if query.is_empty() {
                None
            } else if folded(&title).contains(&query) {
                Some(ListHit::Title)
            } else if let Some(item) = hits.remove(&id) {
                Some(item)
            } else if labels.as_ref().is_some_and(|l| {
                let tag = query.strip_prefix('#').unwrap_or(&query);
                folded(&l.project).contains(&query)
                    || (!tag.is_empty() && l.tags.iter().any(|v| folded(v).contains(tag)))
            }) {
                Some(ListHit::Label)
            } else {
                note_hit(row.get_ref(7)?.as_str()?, &query)
            };
            tasks.push(ListTask {
                id,
                title,
                done: row.get(2)?,
                parent_id: row.get(3)?,
                deadline: row.get(4)?,
                labels,
                hit,
            });
        }
        Ok(tasks)
    }

    fn checklist_hits(&self, query: &str) -> StoreResult<HashMap<String, ListHit>> {
        let mut stmt = self.0.prepare(
            "SELECT task_id,title,done FROM checklist_items
             WHERE task_id NOT IN hidden_tasks ORDER BY task_id,position",
        )?;
        let mut rows = stmt.query([])?;
        let mut hits = HashMap::new();
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            let item = row.get_ref(1)?.as_str()?;
            if !hits.contains_key(id) && folded(item).contains(query) {
                hits.insert(
                    id.to_owned(),
                    ListHit::Checklist {
                        item: item.to_owned(),
                        done: row.get(2)?,
                    },
                );
            }
        }
        Ok(hits)
    }

    /// The editor needs the count of all direct children but only displays
    /// the first 40. Avoid fetching unrelated bodies and label sets.
    pub fn child_preview(&self, id: &str) -> StoreResult<ChildPreview> {
        let mut stmt = self.0.prepare(
            "SELECT id,title,done FROM tasks WHERE parent_id=? AND id NOT IN hidden_tasks
             ORDER BY rowid",
        )?;
        let mut rows = stmt.query([id])?;
        let mut children = ChildPreview::default();
        while let Some(row) = rows.next()? {
            let done = row.get(2)?;
            children.total += 1;
            children.done += usize::from(done);
            if children.rows.len() < 40 {
                children.rows.push((row.get(0)?, row.get(1)?, done));
            }
        }
        Ok(children)
    }

    pub fn task_labels(&self, id: &str) -> StoreResult<Option<Labels>> {
        let row: Option<(String, String)> = self
            .0
            .query_row(
                "SELECT project,tags FROM task_labels WHERE task_id=?",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        row.map(|(project, tags)| Labels::parse(&project, &tags))
            .transpose()
    }
}
