//! Staged storage for opt-in child snapshots, not connected to the HTTP handlers.

use crate::{Task, MAX_LIMIT};
use sqlx::{Sqlite, Transaction};
use uuid::Uuid;

#[derive(Debug)]
pub(super) enum StreamError {
    InvalidCursor,
    WrongGeneration,
    Ahead,
    InvalidLimit,
    InvalidEvent,
    Storage(sqlx::Error),
    Json(serde_json::Error),
}

impl From<sqlx::Error> for StreamError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<serde_json::Error> for StreamError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

pub(super) struct Item {
    pub(super) op_id: Uuid,
    pub(super) seq: i64,
    pub(super) task: Task,
}

pub(super) struct Page {
    pub(super) items: Vec<Item>,
    pub(super) next_cursor: String,
    pub(super) has_more: bool,
}

pub(super) fn encode(generation: Uuid, seq: i64) -> String {
    format!("h1:{generation}:{seq}")
}

fn decode(generation: Uuid, token: &str) -> Result<i64, StreamError> {
    let tail = token.strip_prefix("h1:").ok_or(StreamError::InvalidCursor)?;
    let (id, seq) = tail.split_once(':').ok_or(StreamError::InvalidCursor)?;
    let id = Uuid::parse_str(id).map_err(|_| StreamError::InvalidCursor)?;
    let seq: i64 = seq.parse().map_err(|_| StreamError::InvalidCursor)?;
    if seq < 0 || encode(id, seq) != token {
        return Err(StreamError::InvalidCursor);
    }
    if id != generation {
        return Err(StreamError::WrongGeneration);
    }
    Ok(seq)
}

pub(super) async fn append(
    tx: &mut Transaction<'_, Sqlite>,
    op_id: Uuid,
    task: &Task,
) -> Result<i64, StreamError> {
    if op_id.is_nil() || task.id.is_nil() || task.version <= 0
        || !task.parent_id.is_some_and(|p| !p.is_nil() && p != task.id)
    {
        return Err(StreamError::InvalidEvent);
    }
    let seq = sqlx::query_scalar(
        "INSERT INTO hierarchy_changes (op_id, task_json) VALUES (?, ?) RETURNING seq",
    )
    .bind(op_id.to_string())
    .bind(serde_json::to_string(task)?)
    .fetch_one(&mut **tx)
    .await?;
    Ok(seq)
}

pub(super) async fn read(
    tx: &mut Transaction<'_, Sqlite>,
    generation: Uuid,
    token: Option<&str>,
    limit: u32,
) -> Result<Page, StreamError> {
    if limit == 0 || limit > MAX_LIMIT {
        return Err(StreamError::InvalidLimit);
    }
    let after = token.map(|s| decode(generation, s)).transpose()?.unwrap_or(0);
    let head: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM hierarchy_changes")
        .fetch_one(&mut **tx)
        .await?;
    if after > head {
        return Err(StreamError::Ahead);
    }
    let rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT seq, op_id, task_json FROM hierarchy_changes WHERE seq > ? ORDER BY seq LIMIT ?",
    )
    .bind(after)
    .bind(limit + 1)
    .fetch_all(&mut **tx)
    .await?;
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for (seq, op, json) in rows.into_iter().take(limit as usize) {
        items.push(Item {
            op_id: Uuid::parse_str(&op).map_err(|_| StreamError::InvalidEvent)?,
            seq,
            task: serde_json::from_str(&json)?,
        });
    }
    let next_cursor = encode(generation, items.last().map_or(after, |item| item.seq));
    Ok(Page { items, next_cursor, has_more })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cursor, open_database, parse_cursor};
    use serde_json::json;

    struct Sandbox(std::path::PathBuf);
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn child(id: Uuid, parent: Uuid, version: i64) -> Task {
        serde_json::from_value(json!({
            "id": id, "version": version, "title": "Подзадача", "body_md": "",
            "status": "open", "deadline": null, "parent_id": parent
        })).unwrap()
    }

    #[tokio::test]
    async fn separate_child_stream_keeps_legacy_roots_and_cursor_after_reopen_and_backup() {
        let dir = Sandbox(std::env::temp_dir().join(format!("dayvector-stream-{}", Uuid::new_v4())));
        std::fs::create_dir(&dir.0).unwrap();
        let path = dir.0.join("test.sqlite");
        let backup = dir.0.join("backup.sqlite");
        let app = open_database(&path).await.unwrap();
        let g = app.generation;
        let root = Uuid::new_v4();
        let mut tx = app.pool.begin().await.unwrap();
        sqlx::query("INSERT INTO tasks (id,version,title,body_md,status,search_text) VALUES (?,1,'Main','','open','main')")
            .bind(root.to_string()).execute(&mut *tx).await.unwrap();
        let prior = json!({
            "id": root, "version": 1, "title": "Main", "body_md": "", "status": "open",
            "deadline": null, "time_blocks": [], "checklist": []
        }).to_string();
        sqlx::query("INSERT INTO changes (op_id,task_json) VALUES (?, ?)")
            .bind(Uuid::new_v4().to_string()).bind(&prior).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        let mut tx = app.pool.begin().await.unwrap();
        sqlx::raw_sql(include_str!("../sql/004_hierarchy_stream.sql"))
            .execute(&mut *tx).await.unwrap();
        let empty = read(&mut tx, g, None, 1).await.unwrap();
        assert_eq!(empty.next_cursor, encode(g, 0));
        assert!(empty.items.is_empty() && !empty.has_more);

        let id = Uuid::new_v4();
        let first_op = Uuid::new_v4();
        assert_eq!(append(&mut tx, first_op, &child(id, root, 1)).await.unwrap(), 1);
        assert_eq!(append(&mut tx, Uuid::new_v4(), &child(id, root, 2)).await.unwrap(), 2);
        tx.commit().await.unwrap();
        let mut tx = app.pool.begin().await.unwrap();
        let page = read(&mut tx, g, None, 1).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!((page.items[0].op_id, page.items[0].task.version), (first_op, 1));
        assert_eq!(page.items[0].task.parent_id, Some(root));
        assert!(page.has_more);
        assert!(parse_cursor(g, &page.next_cursor).is_err());
        assert!(matches!(read(&mut tx, g, Some(&cursor(g, 1)), 1).await, Err(StreamError::InvalidCursor)));
        assert!(matches!(read(&mut tx, g, Some(&encode(Uuid::new_v4(), 0)), 1).await, Err(StreamError::WrongGeneration)));
        assert!(matches!(read(&mut tx, g, Some(&encode(g, 3)), 1).await, Err(StreamError::Ahead)));
        tx.commit().await.unwrap();

        let mut tx = app.pool.begin().await.unwrap();
        append(&mut tx, Uuid::new_v4(), &child(id, root, 3)).await.unwrap();
        tx.rollback().await.unwrap();
        // A real SQLite backup of this disposable migrated DB, not a raw copy of a live WAL file.
        sqlx::query("VACUUM INTO ?").bind(backup.to_str().unwrap()).execute(&app.pool).await.unwrap();
        app.pool.close().await;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        for path in [path, backup] {
            let reopened = open_database(&path).await.unwrap();
            assert_eq!(reopened.generation, g);
            let mut tx = reopened.pool.begin().await.unwrap();
            let rest = read(&mut tx, g, Some(&page.next_cursor), 1).await.unwrap();
            assert_eq!(rest.items.len(), 1);
            assert_eq!(rest.items[0].task.version, 2);
            assert!(!rest.has_more);
            let empty = read(&mut tx, g, Some(&rest.next_cursor), 1).await.unwrap();
            assert!(empty.items.is_empty() && !empty.has_more);
            assert_eq!(empty.next_cursor, rest.next_cursor);
            let rows: Vec<(i64, String)> = sqlx::query_as("SELECT seq, task_json FROM changes")
                .fetch_all(&mut *tx).await.unwrap();
            assert_eq!(rows, vec![(1, prior.clone())]);
            assert_eq!(parse_cursor(g, &cursor(g, 1)).unwrap(), 1);
            let title: String = sqlx::query_scalar("SELECT title FROM tasks WHERE id = ? AND parent_id IS NULL")
                .bind(root.to_string()).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(title, "Main");
            tx.commit().await.unwrap();
            reopened.pool.close().await;
        }
    }
}
