//! Immutable create receipts remain in /subtasks. Only updated readers opt
//! into this bounded stream; every row doubles as the exact retry receipt.
use super::*;

pub(super) const CAP: &str = "subtask-update-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    op_id: Uuid,
    task_id: Uuid,
    parent_id: Uuid,
    expected_version: i64,
    title: String,
    body_md: String,
    plan: calendar::Replacement,
}

async fn authorize(
    app: &App,
    db: &mut sqlx::SqliteConnection,
    headers: &HeaderMap,
    generation: Uuid,
) -> ResultApi<Actor> {
    let actor = authenticate(db, headers).await?;
    subtask_create::authorization(app, headers, actor.scope)?;
    if !app.subtask_update
        || !app.subtask_plan
        || !capabilities::contains(headers, subtask_create::PLAN)
        || !capabilities::contains(headers, CAP)
    {
        return Err(ApiError::missing());
    }
    let current: String =
        sqlx::query_scalar("SELECT generation FROM server_meta WHERE singleton=1")
            .fetch_one(db)
            .await?;
    if generation != app.generation || current != generation.to_string() {
        return Err(ApiError::new(
            StatusCode::GONE,
            "cursor_expired",
            "Изменилась история подзадач.",
        ));
    }
    Ok(actor)
}

fn cursor_for(g: Uuid, seq: i64) -> String {
    format!("u1:{g}:{seq}")
}

pub(super) async fn submit(
    State(app): State<App>,
    headers: HeaderMap,
    Path(g): Path<Uuid>,
    Json(cmd): Json<Update>,
) -> ResultApi<Json<Commit>> {
    let mut tx = app.pool.begin_with("BEGIN IMMEDIATE").await?;
    let actor = authorize(&app, &mut tx, &headers, g).await?;
    let op = check_uuid(cmd.op_id)?.to_string();
    let id = check_uuid(cmd.task_id)?.to_string();
    let parent = check_uuid(cmd.parent_id)?.to_string();
    let hash = digest(&serde_json::to_vec(&cmd).map_err(|_| ApiError::internal())?);
    if let Some(row) =
        sqlx::query("SELECT seq,request_hash,task_json FROM subtask_updates WHERE op_id=?")
            .bind(&op)
            .fetch_optional(&mut *tx)
            .await?
    {
        if row.try_get::<Vec<u8>, _>("request_hash")? != hash {
            return Err(subtask_create::op_conflict());
        }
        let task =
            serde_json::from_str(row.try_get("task_json")?).map_err(|_| ApiError::internal())?;
        let seq = row.try_get("seq")?;
        tx.commit().await?;
        return Ok(Json(Commit {
            op_id: cmd.op_id,
            cursor: cursor_for(g, seq),
            task,
        }));
    }
    let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM hierarchy_changes WHERE op_id=?1) OR EXISTS(SELECT 1 FROM receipts WHERE op_id=?1)")
        .bind(&op).fetch_one(&mut *tx).await?;
    if used {
        return Err(subtask_create::op_conflict());
    }
    let row=sqlx::query("SELECT id,version,title,body_md,status,deadline_json,parent_id FROM tasks
        WHERE id=?1 AND parent_id=?2 AND EXISTS(SELECT 1 FROM tasks p WHERE p.id=?2 AND p.parent_id IS NULL)")
        .bind(&id).bind(&parent).fetch_optional(&mut *tx).await?.ok_or_else(ApiError::missing)?;
    let mut task = task_for_read(row, true)?;
    calendar::fill_card(&mut tx, &mut task).await?;
    if task.version != cmd.expected_version {
        return Err(ApiError::version(task));
    }
    task.title = valid_title(&cmd.title)?;
    task.body_md = valid_note(&cmd.body_md)?;
    task.version = task.version.checked_add(1).ok_or_else(ApiError::internal)?;
    calendar::replace_plan(&mut tx, &mut task, cmd.plan).await?;
    let deadline = task
        .deadline
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| ApiError::internal())?;
    let result = sqlx::query(
        "UPDATE tasks SET title=?,body_md=?,search_text=?,status=?,deadline_json=?,version=?
        WHERE id=? AND parent_id=? AND version=?",
    )
    .bind(&task.title)
    .bind(&task.body_md)
    .bind(task.search_text())
    .bind(task.status.value())
    .bind(deadline)
    .bind(task.version)
    .bind(&id)
    .bind(&parent)
    .bind(cmd.expected_version)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err(ApiError::internal());
    }
    let seq=sqlx::query("INSERT INTO subtask_updates(op_id,request_hash,task_id,version,token_id,task_json) VALUES(?,?,?,?,?,?)")
        .bind(&op).bind(hash.as_slice()).bind(&id).bind(task.version).bind(actor.id.to_string())
        .bind(serde_json::to_string(&task).map_err(|_|ApiError::internal())?)
        .execute(&mut *tx).await?.last_insert_rowid();
    tx.commit().await?;
    Ok(Json(Commit {
        op_id: cmd.op_id,
        cursor: cursor_for(g, seq),
        task,
    }))
}

pub(super) async fn changes(
    State(app): State<App>,
    headers: HeaderMap,
    Path(g): Path<Uuid>,
    Query(query): Query<ChangeQuery>,
) -> ResultApi<Json<ChangePage>> {
    let mut tx = app.pool.begin().await?;
    authorize(&app, &mut tx, &headers, g).await?;
    let invalid = || ApiError::malformed("Некорректный курсор обновлений.");
    let after = match query.cursor {
        None => 0,
        Some(s) => {
            let n = s
                .rsplit(':')
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or_else(invalid)?;
            if n < 0 || s != cursor_for(g, n) {
                return Err(invalid());
            }
            n
        }
    };
    let head: i64 = sqlx::query_scalar("SELECT coalesce(max(seq),0) FROM subtask_updates")
        .fetch_one(&mut *tx)
        .await?;
    if after > head {
        return Err(invalid());
    }
    let limit = page_limit(query.limit)?.min(16);
    let rows = sqlx::query(
        "SELECT seq,op_id,task_json FROM subtask_updates WHERE seq>? ORDER BY seq LIMIT ?",
    )
    .bind(after)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    let mut last = after;
    let mut items = Vec::new();
    for row in rows {
        last = row.try_get("seq")?;
        items.push(Commit {
            op_id: Uuid::parse_str(row.try_get("op_id")?).map_err(|_| ApiError::internal())?,
            cursor: cursor_for(g, last),
            task: serde_json::from_str(row.try_get("task_json")?)
                .map_err(|_| ApiError::internal())?,
        });
    }
    tx.commit().await?;
    Ok(Json(ChangePage {
        items,
        next_cursor: cursor_for(g, last),
        has_more: last < head,
    }))
}
