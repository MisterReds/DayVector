//! Restricted create/read contract. Existing top-level cards cannot be converted into children.
use crate::{
    authenticate, calendar, capabilities, check_uuid, digest, hierarchy_stream as stream, lookup, page_limit,
    valid_note, valid_title, AnyError, ApiError, App, ChangePage, ChangeQuery, Commit, ResultApi,
    Scope, Task, TaskStatus,
};
use axum::{
    extract::{rejection::JsonRejection, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
#[cfg(debug_assertions)]
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};
use uuid::Uuid;

pub(super) const CAPABILITY: &str = "subtask-create-read-v1";
pub(super) const PLAN: &str = "subtask-plan-v1";

#[cfg(debug_assertions)]
pub(super) async fn check_path(path: &std::path::Path) -> Result<bool, AnyError> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {}
        Err(e) => return Err(e.into()),
        _ => return Err("fixture path must be a regular file".into()),
    }
    let opts = SqliteConnectOptions::new().filename(path).read_only(true);
    let mut db = SqliteConnection::connect_with(&opts).await?;
    let marker: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hierarchy_fixture_receipts')",
    ).fetch_one(&mut db).await?;
    if !marker {
        return Err("refusing an existing non-fixture database".into());
    }
    Ok(false)
}

#[cfg(debug_assertions)]
pub(super) async fn prepare_fixture(app: &App) -> Result<(), AnyError> {
    let mut tx = app.pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(include_str!("../sql/004_hierarchy_stream.sql"))
        .execute(&mut *tx).await?;
    sqlx::raw_sql(
        "CREATE TABLE hierarchy_fixture_receipts (
            seq INTEGER PRIMARY KEY REFERENCES hierarchy_changes(seq),
            request_hash BLOB NOT NULL CHECK(length(request_hash)=32)
         ) STRICT;"
    ).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn prepare_production(app: &App) -> Result<(), AnyError> {
    let mut tx = app.pool.begin_with("BEGIN IMMEDIATE").await?;
    let fixture: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='hierarchy_fixture_receipts')",
    ).fetch_one(&mut *tx).await?;
    if fixture {
        return Err("refusing to promote a test hierarchy database".into());
    }
    let v: u32 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&mut *tx).await?;
    if v == 3 {
        sqlx::raw_sql(include_str!("../sql/004_hierarchy_stream.sql"))
            .execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("../sql/005_subtask_receipts.sql"))
            .execute(&mut *tx).await?;
    }
    if app.subtask_plan && v < 5 {
        // Older binaries must not serve the new stored snapshots without their projection.
        sqlx::raw_sql("PRAGMA user_version = 5").execute(&mut *tx).await?;
    }
    if app.subtask_update {
        sqlx::raw_sql(include_str!("../sql/subtask_updates.sql")).execute(&mut *tx).await?;
    }
    // Fail closed rather than advertise the endpoint on an incomplete restored DB.
    sqlx::query("SELECT seq FROM hierarchy_changes LIMIT 0").execute(&mut *tx).await?;
    sqlx::query("SELECT seq,request_hash FROM subtask_create_receipts LIMIT 0")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    op_id: Uuid,
    task_id: Uuid,
    parent_id: Uuid,
    title: String,
    #[serde(default)]
    body_md: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial: Option<calendar::InitialSubtask>,
}

fn wants_plan(app: &App, headers: &HeaderMap) -> ResultApi<bool> {
    let requested = capabilities::contains(headers, PLAN);
    if requested && !app.subtask_plan {
        return Err(ApiError::missing());
    }
    Ok(requested)
}

// The old reader accepts only open, empty-plan snapshots. Preserve its cursor
// and task identity even when another client sends a richer initial card.
fn projection(mut task: Task, rich: bool) -> Task {
    if !rich {
        task.status = TaskStatus::Open;
        task.deadline = None;
        task.time_blocks.clear();
        task.checklist.clear();
    }
    task
}

pub(super) fn authorization(app: &App, headers: &HeaderMap, scope: Scope) -> ResultApi<()> {
    if scope != Scope::Replica {
        return Err(ApiError::forbidden());
    }
    let enabled = if app.hierarchy_fixture {
        capabilities::requests_hierarchy_v1(headers)
    } else {
        app.subtask_create_read && capabilities::contains(headers, CAPABILITY)
    };
    if !enabled {
        return Err(ApiError::missing());
    }
    Ok(())
}

pub(super) fn op_conflict() -> ApiError {
    ApiError::new(StatusCode::CONFLICT, "idempotency_mismatch", "Этот op_id уже принят для другой команды.")
}

pub(super) async fn create(
    State(app): State<App>,
    headers: HeaderMap,
    body: Result<Json<Create>, JsonRejection>,
) -> ResultApi<Json<Commit>> {
    {
        let mut db = app.pool.acquire().await?;
        authorization(&app, &headers, authenticate(&mut db, &headers).await?.scope)?;
    }
    let Json(cmd) = body.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(err.status(), "body_too_large", "Команда превышает 32 КиБ.")
        } else {
            ApiError::malformed("Некорректная команда.")
        }
    })?;
    let rich = wants_plan(&app, &headers)?;
    if cmd.initial.is_some() && !rich {
        return Err(ApiError::invalid("Расширенная карточка требует subtask-plan-v1."));
    }
    check_uuid(cmd.op_id)?;
    check_uuid(cmd.task_id)?;
    check_uuid(cmd.parent_id)?;
    if cmd.task_id == cmd.parent_id {
        return Err(ApiError::invalid("Нельзя указать задачу как собственного родителя."));
    }
    let hash = digest(&serde_json::to_vec(&cmd).map_err(|_| ApiError::internal())?);
    let mut tx = app.pool.begin_with("BEGIN IMMEDIATE").await?;
    authorization(&app, &headers, authenticate(&mut tx, &headers).await?.scope)?;
    let op = cmd.op_id.to_string();
    let read_receipt = if app.hierarchy_fixture {
        "SELECT c.seq,c.task_json,r.request_hash FROM hierarchy_changes c
         JOIN hierarchy_fixture_receipts r USING(seq) WHERE c.op_id=?"
    } else {
        "SELECT c.seq,c.task_json,r.request_hash FROM hierarchy_changes c
         JOIN subtask_create_receipts r USING(seq) WHERE c.op_id=?"
    };
    if let Some(row) = sqlx::query(read_receipt).bind(&op).fetch_optional(&mut *tx).await? {
        if row.try_get::<Vec<u8>, _>("request_hash")? != hash {
            return Err(op_conflict());
        }
        let seq = row.try_get("seq")?;
        let task = serde_json::from_str(row.try_get("task_json")?).map_err(|_| ApiError::internal())?;
        tx.commit().await?;
        return Ok(Json(Commit { op_id: cmd.op_id, cursor: stream::encode(app.generation, seq), task:projection(task, rich) }));
    }
    crate::check_other_journals(&mut tx, &op, crate::Journal::CreateChild).await?;
    if lookup(&mut tx, cmd.parent_id).await?.is_none() {
        return Err(ApiError::missing());
    }
    let occupied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?)")
        .bind(cmd.task_id.to_string()).fetch_one(&mut *tx).await?;
    if occupied {
        return Err(ApiError::new(StatusCode::CONFLICT, "task_exists", "Задача уже существует."));
    }
    let mut task = Task {
        id: cmd.task_id, version: 1, title: valid_title(&cmd.title)?,
        body_md: valid_note(&cmd.body_md)?, status: TaskStatus::Open, deadline: None,
        time_blocks: Vec::new(), checklist: Vec::new(), parent_id: Some(cmd.parent_id),
    };
    sqlx::query("INSERT INTO tasks (id,version,title,body_md,status,search_text,parent_id) VALUES (?,1,?,?,'open',?,?)")
        .bind(task.id.to_string()).bind(&task.title).bind(&task.body_md).bind(task.search_text())
        .bind(cmd.parent_id.to_string()).execute(&mut *tx).await?;
    if let Some(initial) = cmd.initial {
        calendar::initialize_subtask(&mut tx, &mut task, initial).await?;
    }
    let seq = stream::append(&mut tx, cmd.op_id, &task).await.map_err(|_| ApiError::internal())?;
    let save_receipt = if app.hierarchy_fixture {
        "INSERT INTO hierarchy_fixture_receipts(seq,request_hash) VALUES (?,?)"
    } else {
        "INSERT INTO subtask_create_receipts(seq,request_hash) VALUES (?,?)"
    };
    sqlx::query(save_receipt)
        .bind(seq).bind(hash.as_slice()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(Commit { op_id: cmd.op_id, cursor: stream::encode(app.generation, seq), task:projection(task, rich) }))
}

pub(super) async fn changes(
    State(app): State<App>,
    headers: HeaderMap,
    query: Result<Query<ChangeQuery>, axum::extract::rejection::QueryRejection>,
) -> ResultApi<Json<ChangePage>> {
    let mut tx = app.pool.begin().await?;
    authorization(&app, &headers, authenticate(&mut tx, &headers).await?.scope)?;
    let rich = wants_plan(&app, &headers)?;
    let Query(query) = query.map_err(|_| ApiError::malformed("Некорректные параметры."))?;
    let page = stream::read(&mut tx, app.generation, query.cursor.as_deref(), u32::try_from(page_limit(query.limit)?).map_err(|_| ApiError::internal())?)
        .await.map_err(|err| match err {
            stream::StreamError::InvalidCursor | stream::StreamError::Ahead => ApiError::malformed("Некорректный курсор."),
            stream::StreamError::WrongGeneration => ApiError::new(StatusCode::GONE, "cursor_expired", "Курсор принадлежит другой истории."),
            _ => ApiError::internal(),
        })?;
    tx.commit().await?;
    let items = page.items.into_iter().map(|item| Commit {
        op_id: item.op_id, cursor: stream::encode(app.generation, item.seq), task: projection(item.task, rich),
    }).collect();
    Ok(Json(ChangePage { items, next_cursor: page.next_cursor, has_more: page.has_more }))
}
