mod calendar;
mod capabilities;
#[allow(dead_code)]
mod journal_projection;
#[allow(dead_code)]
mod hierarchy_stream;
mod subtask_create;
mod subtask_update;
#[allow(dead_code)]
mod task_hierarchy;

use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use planner_domain::Title;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow},
    Row, Sqlite, SqlitePool, Transaction,
};
use std::{error::Error, net::SocketAddr, path::Path as FsPath, time::Duration};
use subtle::ConstantTimeEq;
use tower_http::timeout::TimeoutLayer;
use uuid::Uuid;

const MAX_BODY: usize = 32 * 1024;
const MAX_NOTE: usize = 16 * 1024;
const MAX_LIMIT: u32 = 50;
const PROTOCOL: u8 = 1;
const APP_ID: i64 = 0x4456_5931;
type ResultApi<T> = Result<T, ApiError>;
type AnyError = Box<dyn Error + Send + Sync>;

#[derive(Clone)]
struct App {
    pool: SqlitePool,
    generation: Uuid,
    hierarchy_fixture: bool,
    subtask_create_read: bool,
    subtask_plan: bool,
    subtask_update: bool,
    schema_version: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Replica,
    Read,
    LimitedWrite,
}

impl Scope {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "replica" => Some(Self::Replica),
            "read" => Some(Self::Read),
            "limited-write" => Some(Self::LimitedWrite),
            _ => None,
        }
    }
    fn value(self) -> &'static str {
        match self {
            Self::Replica => "replica",
            Self::Read => "read",
            Self::LimitedWrite => "limited-write",
        }
    }
    fn can_submit(self, action: &Action) -> bool {
        self == Self::Replica
            || (self == Self::LimitedWrite && matches!(action, Action::CreateInboxTask { .. }))
    }
}

struct Actor {
    id: Uuid,
    scope: Scope,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
    details: Option<Box<Value>>,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
            details: None,
        }
    }
    fn internal() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "Хранилище временно недоступно.",
        )
    }
    fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "Нужен действительный токен.",
        )
    }
    fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "У этого токена нет нужного разрешения.",
        )
    }
    fn malformed(message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }
    fn invalid(message: &'static str) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_value", message)
    }
    fn missing() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Задача не найдена.")
    }
    fn version(task: Task) -> Self {
        let mut err = Self::new(
            StatusCode::CONFLICT,
            "version_conflict",
            "Задача изменилась. Проверьте текущую версию.",
        );
        err.details = Some(Box::new(json!({"current": task, "entity_type": "task"})));
        err
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(_: sqlx::Error) -> Self {
        Self::internal()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut payload = json!({
            "code": self.code, "message": self.message, "request_id": Uuid::new_v4(),
        });
        if let Some(details) = self.details {
            payload["details"] = *details;
        }
        let mut response = (self.status, Json(payload)).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                "www-authenticate",
                axum::http::HeaderValue::from_static("Bearer"),
            );
        }
        response
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TaskStatus {
    Open,
    InProgress,
    Done,
    Cancelled,
}

impl TaskStatus {
    fn value(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
    fn parse(s: &str) -> ResultApi<Self> {
        match s {
            "open" => Ok(Self::Open),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(ApiError::internal()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Task {
    id: Uuid,
    version: i64,
    title: String,
    body_md: String,
    status: TaskStatus,
    #[serde(default)]
    deadline: Option<calendar::Deadline>,
    #[serde(default)]
    time_blocks: Vec<calendar::Block>,
    #[serde(default)]
    checklist: Vec<calendar::CheckItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default)]
    parent_id: Option<Uuid>,
}

impl Task {
    fn from_row(row: SqliteRow) -> ResultApi<Self> {
        Ok(Self {
            id: Uuid::parse_str(row.try_get("id")?).map_err(|_| ApiError::internal())?,
            version: row.try_get("version")?,
            title: row.try_get("title")?,
            body_md: row.try_get("body_md")?,
            status: TaskStatus::parse(row.try_get("status")?)?,
            deadline: row
                .try_get::<Option<String>, _>("deadline_json")?
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| ApiError::internal())?,
            time_blocks: Vec::new(),
            checklist: Vec::new(),
            parent_id: None,
        })
    }
    fn search_text(&self) -> String {
        format!(
            "{}\n{}",
            self.title.to_lowercase(),
            self.body_md.to_lowercase()
        )
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Command {
    op_id: Uuid,
    device_id: Uuid,
    protocol_version: u8,
    action: Action,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    CreateInboxTask {
        task_id: Uuid,
        title: String,
        #[serde(default)]
        body_md: String,
    },
    PatchTask {
        task_id: Uuid,
        expected_version: i64,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        body_md: Option<String>,
        #[serde(default)]
        status: Option<TaskStatus>,
    },
    SetTaskDeadline {
        task_id: Uuid,
        expected_version: i64,
        #[serde(deserialize_with = "calendar::supplied")]
        deadline: Option<calendar::Deadline>,
    },
    PutTimeBlock {
        task_id: Uuid,
        block_id: Uuid,
        #[serde(deserialize_with = "calendar::supplied")]
        expected_version: Option<i64>,
        start_utc: String,
        end_utc: String,
        display_tzid: String,
    },
    DeleteTimeBlock {
        task_id: Uuid,
        block_id: Uuid,
        expected_version: i64,
    },
    PutChecklistItem {
        task_id: Uuid,
        item_id: Uuid,
        #[serde(deserialize_with = "calendar::supplied")]
        expected_version: Option<i64>,
        title: String,
        done: bool,
        position: u16,
    },
    DeleteChecklistItem {
        task_id: Uuid,
        item_id: Uuid,
        expected_version: i64,
    },
}

impl Action {
    fn kind(&self) -> &'static str {
        match self {
            Self::CreateInboxTask { .. } => "create_inbox_task",
            Self::PatchTask { .. } => "patch_task",
            Self::SetTaskDeadline { .. } => "set_task_deadline",
            Self::PutTimeBlock { .. } => "put_time_block",
            Self::DeleteTimeBlock { .. } => "delete_time_block",
            Self::PutChecklistItem { .. } => "put_checklist_item",
            Self::DeleteChecklistItem { .. } => "delete_checklist_item",
        }
    }
}

#[derive(Serialize)]
struct Commit {
    op_id: Uuid,
    cursor: String,
    task: Task,
}

#[derive(Serialize)]
struct ChangePage {
    items: Vec<Commit>,
    next_cursor: String,
    has_more: bool,
}

#[derive(Serialize)]
struct TaskPage {
    items: Vec<Task>,
    next_page: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskQuery {
    inbox: Option<bool>,
    status: Option<TaskStatus>,
    q: Option<String>,
    page: Option<String>,
    limit: Option<u32>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeQuery {
    cursor: Option<String>,
    limit: Option<u32>,
}

fn check_uuid(id: Uuid) -> ResultApi<Uuid> {
    if id.is_nil() {
        return Err(ApiError::invalid("Нельзя использовать пустой UUID."));
    }
    Ok(id)
}

fn valid_title(s: &str) -> ResultApi<String> {
    let title = Title::parse(s).map_err(ApiError::invalid)?;
    if title.as_str().len() > 512 {
        return Err(ApiError::invalid("Название слишком длинное."));
    }
    Ok(title.as_str().to_owned())
}

fn valid_note(s: &str) -> ResultApi<String> {
    if s.len() > MAX_NOTE || s.contains('\0') {
        return Err(ApiError::invalid(
            "Заметка слишком длинная или содержит запрещённый символ.",
        ));
    }
    Ok(s.to_owned())
}

fn page_limit(l: Option<u32>) -> ResultApi<i64> {
    let l = l.unwrap_or(25);
    if l == 0 || l > MAX_LIMIT {
        return Err(ApiError::malformed(
            "Размер страницы должен быть от 1 до 50.",
        ));
    }
    Ok(i64::from(l))
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn parse_auth(headers: &HeaderMap) -> ResultApi<(Uuid, [u8; 32])> {
    let mut values = headers.get_all("authorization").iter();
    let auth = values
        .next()
        .and_then(|value| value.to_str().ok())
        .ok_or_else(ApiError::unauthorized)?;
    if values.next().is_some() || auth.len() != 112 {
        return Err(ApiError::unauthorized());
    }
    let (scheme, token) = auth.split_once(' ').ok_or_else(ApiError::unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(ApiError::unauthorized());
    }
    let body = token
        .strip_prefix("dv1.")
        .ok_or_else(ApiError::unauthorized)?;
    let (id, secret) = body.split_once('.').ok_or_else(ApiError::unauthorized)?;
    if id.len() != 36 || secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError::unauthorized());
    }
    let id = Uuid::parse_str(id).map_err(|_| ApiError::unauthorized())?;
    Ok((id, digest(token.as_bytes())))
}

async fn authenticate(db: &mut sqlx::SqliteConnection, headers: &HeaderMap) -> ResultApi<Actor> {
    let (id, hash) = parse_auth(headers)?;
    let row =
        sqlx::query("SELECT scope, secret_hash FROM tokens WHERE id = ? AND revoked_at IS NULL")
            .bind(id.to_string())
            .fetch_optional(db)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
    let stored: Vec<u8> = row.try_get("secret_hash")?;
    if !bool::from(stored.as_slice().ct_eq(hash.as_slice())) {
        return Err(ApiError::unauthorized());
    }
    let scope: &str = row.try_get("scope")?;
    let scope = Scope::parse(scope).ok_or_else(ApiError::internal)?;
    Ok(Actor { id, scope })
}

async fn lookup(db: &mut sqlx::SqliteConnection, id: Uuid) -> ResultApi<Option<Task>> {
    let Some(row) = sqlx::query(
        "SELECT id, version, title, body_md, status, deadline_json FROM tasks WHERE id = ? AND parent_id IS NULL",
    )
    .bind(id.to_string())
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    let mut task = Task::from_row(row)?;
    calendar::fill_card(db, &mut task).await?;
    Ok(Some(task))
}

async fn get_task(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ResultApi<Json<Task>> {
    let mut db = app.pool.begin().await?;
    authenticate(&mut db, &headers).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::malformed("Некорректный UUID."))?;
    let hierarchy = cfg!(debug_assertions) && app.schema_version < 4 && capabilities::requests_hierarchy_v1(&headers);
    let row = sqlx::query(
        "SELECT id, version, title, body_md, status, deadline_json, parent_id FROM tasks
         WHERE id = ? AND (? OR parent_id IS NULL)",
    )
    .bind(id.to_string())
    .bind(hierarchy)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(ApiError::missing)?;
    let mut task = task_for_read(row, hierarchy)?;
    calendar::fill_card(&mut db, &mut task).await?;
    db.commit().await?;
    Ok(Json(task))
}

fn task_for_read(row: SqliteRow, hierarchy: bool) -> ResultApi<Task> {
    let parent: Option<String> = if hierarchy { row.try_get("parent_id")? } else { None };
    let mut task = Task::from_row(row)?;
    task.parent_id = parent
        .map(|value| Uuid::parse_str(&value).map_err(|_| ApiError::internal()))
        .transpose()?;
    Ok(task)
}

fn filter_identity(inbox: bool, status: Option<TaskStatus>, q: &str) -> String {
    // Q may contain delimiters; length is unambiguous because q occupies the tail.
    let status = status.map(TaskStatus::value).unwrap_or("all");
    let hash = digest(format!("{}|{}|{}", inbox, status, q).as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

async fn list_tasks(
    State(app): State<App>,
    headers: HeaderMap,
    query: Result<Query<TaskQuery>, axum::extract::rejection::QueryRejection>,
) -> ResultApi<Json<TaskPage>> {
    let mut db = app.pool.begin().await?;
    authenticate(&mut db, &headers).await?;
    let Query(query) = query.map_err(|_| ApiError::malformed("Некорректные фильтры."))?;
    let limit = page_limit(query.limit)?;
    let inbox = query.inbox.unwrap_or(false);
    let q = query.q.unwrap_or_default().trim().to_lowercase();
    if q.len() > 512 || q.contains('\0') {
        return Err(ApiError::malformed("Некорректная строка поиска."));
    }
    let hierarchy = cfg!(debug_assertions) && app.schema_version < 4 && capabilities::requests_hierarchy_v1(&headers);
    let legacy_identity = filter_identity(inbox, query.status, &q);
    let identity = if hierarchy { format!("h1-{legacy_identity}") } else { legacy_identity };
    let after = match query.page {
        None => String::new(),
        Some(page) => {
            let (filter, id) = page
                .split_once(':')
                .ok_or_else(|| ApiError::malformed("Некорректная страница."))?;
            if filter != identity {
                return Err(ApiError::malformed("Страница относится к другому фильтру."));
            }
            Uuid::parse_str(id)
                .map_err(|_| ApiError::malformed("Некорректная страница."))?
                .to_string()
        }
    };
    let mut items = sqlx::query(
        "SELECT id, version, title, body_md, status, deadline_json, parent_id FROM tasks
         WHERE id > ? AND (? OR parent_id IS NULL) AND (? = 0 OR status IN ('open', 'in_progress'))
         AND (? IS NULL OR status = ?) AND (? = '' OR instr(search_text, ?) > 0)
         ORDER BY id LIMIT ?",
    )
    .bind(after)
    .bind(hierarchy)
    .bind(inbox)
    .bind(query.status.map(TaskStatus::value))
    .bind(query.status.map(TaskStatus::value))
    .bind(&q)
    .bind(&q)
    .bind(limit + 1)
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .map(|row| task_for_read(row, hierarchy))
    .collect::<ResultApi<Vec<_>>>()?;
    let more = items.len() > limit as usize;
    if more {
        items.pop();
    }
    for task in &mut items {
        calendar::fill_card(&mut db, task).await?;
    }
    db.commit().await?;
    let next_page = items
        .last()
        .filter(|_| more)
        .map(|task| format!("{identity}:{}", task.id));
    Ok(Json(TaskPage { items, next_page }))
}

fn cursor(generation: Uuid, seq: i64) -> String {
    format!("{generation}:{seq}")
}

fn parse_cursor(generation: Uuid, value: &str) -> ResultApi<i64> {
    let bad = || ApiError::malformed("Некорректный курсор.");
    let (id, seq) = value.split_once(':').ok_or_else(bad)?;
    let id = Uuid::parse_str(id).map_err(|_| bad())?;
    let seq = seq
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .ok_or_else(bad)?;
    if id != generation {
        return Err(ApiError::new(
            StatusCode::GONE,
            "cursor_expired",
            "Курсор принадлежит другой истории.",
        ));
    }
    Ok(seq)
}

async fn changes(
    State(app): State<App>,
    headers: HeaderMap,
    query: Result<Query<ChangeQuery>, axum::extract::rejection::QueryRejection>,
) -> ResultApi<Json<ChangePage>> {
    let mut read = app.pool.begin().await?;
    if authenticate(&mut read, &headers).await?.scope != Scope::Replica {
        return Err(ApiError::forbidden());
    }
    let Query(query) = query.map_err(|_| ApiError::malformed("Некорректные параметры журнала."))?;
    let limit = page_limit(query.limit)?;
    let after = query
        .cursor
        .as_deref()
        .map(|s| parse_cursor(app.generation, s))
        .transpose()?
        .unwrap_or(0);
    let head: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM changes")
        .fetch_one(&mut *read)
        .await?;
    if after > head {
        return Err(ApiError::malformed("Курсор опережает журнал."));
    }
    let rows =
        sqlx::query("SELECT seq, op_id, task_json FROM changes WHERE seq > ? ORDER BY seq LIMIT ?")
            .bind(after)
            .bind(limit + 1)
            .fetch_all(&mut *read)
            .await?;
    read.commit().await?;
    let has_more = rows.len() > limit as usize;
    let mut next_cursor = cursor(app.generation, after);
    let mut items = Vec::new();
    for row in rows.into_iter().take(limit as usize) {
        next_cursor = cursor(app.generation, row.try_get("seq")?);
        items.push(Commit {
            op_id: Uuid::parse_str(row.try_get("op_id")?).map_err(|_| ApiError::internal())?,
            cursor: next_cursor.clone(),
            task: serde_json::from_str(row.try_get("task_json")?)
                .map_err(|_| ApiError::internal())?,
        });
    }
    Ok(Json(ChangePage {
        items,
        next_cursor,
        has_more,
    }))
}

async fn meta(State(app): State<App>, headers: HeaderMap) -> ResultApi<Json<Value>> {
    let mut db = app.pool.acquire().await?;
    let actor = authenticate(&mut db, &headers).await?;
    let mut reply = json!({
        "protocol_versions": [PROTOCOL],
        "generation": app.generation,
        "scope": actor.scope.value(),
        "limits": { "page": MAX_LIMIT, "command_bytes": MAX_BODY, "note_bytes": MAX_NOTE },
        "change_retention": "uncompacted",
        "features": ["task_cards", "task_changes", "task_search", "deadlines", "time_blocks", "checklist", "days"],
    });
    if app.hierarchy_fixture && actor.scope == Scope::Replica {
        reply["fixture_capabilities"] = json!(["subtask-create-read-v1"]);
    }
    if app.subtask_create_read && actor.scope == Scope::Replica {
        reply["capabilities"] = if app.subtask_update {
            json!([subtask_create::CAPABILITY, subtask_create::PLAN, subtask_update::CAP])
        } else if app.subtask_plan {
            json!([subtask_create::CAPABILITY, subtask_create::PLAN])
        } else {
            json!([subtask_create::CAPABILITY])
        };
    }
    Ok(Json(reply))
}

async fn apply_action(tx: &mut Transaction<'_, Sqlite>, action: Action) -> ResultApi<Task> {
    match action {
        Action::CreateInboxTask {
            task_id,
            title,
            body_md,
        } => {
            let task = Task {
                id: check_uuid(task_id)?,
                version: 1,
                title: valid_title(&title)?,
                body_md: valid_note(&body_md)?,
                status: TaskStatus::Open,
                deadline: None,
                time_blocks: Vec::new(),
                checklist: Vec::new(),
                parent_id: None,
            };
            if let Some(existing) = lookup(tx, task.id).await? {
                return Err(ApiError::version(existing));
            }
            let occupied: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ?)")
                .bind(task.id.to_string()).fetch_one(&mut **tx).await?;
            if occupied {
                return Err(ApiError::missing());
            }
            sqlx::query("INSERT INTO tasks (id, version, title, body_md, status, search_text) VALUES (?, 1, ?, ?, 'open', ?)")
                .bind(task.id.to_string()).bind(&task.title).bind(&task.body_md).bind(task.search_text())
                .execute(&mut **tx).await?;
            Ok(task)
        }
        Action::PatchTask {
            task_id,
            expected_version,
            title,
            body_md,
            status,
        } => {
            if expected_version <= 0 || (title.is_none() && body_md.is_none() && status.is_none()) {
                return Err(ApiError::invalid(
                    "Нужны положительная версия и хотя бы одно изменяемое поле.",
                ));
            }
            let mut task = lookup(tx, check_uuid(task_id)?)
                .await?
                .ok_or_else(ApiError::missing)?;
            if task.version != expected_version {
                return Err(ApiError::version(task));
            }
            if let Some(value) = title {
                task.title = valid_title(&value)?;
            }
            if let Some(value) = body_md {
                task.body_md = valid_note(&value)?;
            }
            if let Some(value) = status {
                task.status = value;
            }
            task.version = task.version.checked_add(1).ok_or_else(ApiError::internal)?;
            sqlx::query("UPDATE tasks SET version = ?, title = ?, body_md = ?, status = ?, search_text = ? WHERE id = ? AND version = ?")
                .bind(task.version).bind(&task.title).bind(&task.body_md).bind(task.status.value()).bind(task.search_text())
                .bind(task.id.to_string()).bind(expected_version).execute(&mut **tx).await?;
            Ok(task)
        }
        Action::SetTaskDeadline {
            task_id,
            expected_version,
            deadline,
        } => calendar::set_deadline(tx, task_id, expected_version, deadline).await,
        Action::PutTimeBlock {
            task_id,
            block_id,
            expected_version,
            start_utc,
            end_utc,
            display_tzid,
        } => {
            calendar::put_block(
                tx,
                calendar::BlockWrite {
                    task_id,
                    block_id,
                    expected_version,
                    start_utc,
                    end_utc,
                    display_tzid,
                },
            )
            .await
        }
        Action::DeleteTimeBlock {
            task_id,
            block_id,
            expected_version,
        } => calendar::delete_block(tx, task_id, block_id, expected_version).await,
        Action::PutChecklistItem {
            task_id,
            item_id,
            expected_version,
            title,
            done,
            position,
        } => {
            calendar::put_item(
                tx,
                calendar::ItemWrite {
                    task_id,
                    item_id,
                    expected_version,
                    title,
                    done,
                    position,
                },
            )
            .await
        }
        Action::DeleteChecklistItem {
            task_id,
            item_id,
            expected_version,
        } => calendar::delete_item(tx, task_id, item_id, expected_version).await,
    }
}

// The three journals share one op_id namespace. Check after replaying an
// existing local receipt so historical retries stay readable. Even a legacy
// server can reopen v4/v5 with the extra endpoints disabled.
enum Journal {
    Root,
    CreateChild,
}

async fn check_other_journals(
    tx: &mut Transaction<'_, Sqlite>,
    op: &str,
    journal: Journal,
) -> ResultApi<()> {
    if matches!(journal, Journal::CreateChild) {
        let taken: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM receipts WHERE op_id=?)")
            .bind(op)
            .fetch_one(&mut **tx)
            .await?;
        if taken {
            return Err(subtask_create::op_conflict());
        }
    }
    // v5 can be plan-only (no updates table); v3 may be a debug fixture.
    let (children, updates): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hierarchy_changes'),
                EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='subtask_updates')",
    ).fetch_one(&mut **tx).await?;
    if children && matches!(journal, Journal::Root) {
        let taken: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM hierarchy_changes WHERE op_id=?)")
                .bind(op)
                .fetch_one(&mut **tx)
                .await?;
        if taken {
            return Err(subtask_create::op_conflict());
        }
    }
    if updates {
        let taken: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM subtask_updates WHERE op_id=?)")
                .bind(op)
                .fetch_one(&mut **tx)
                .await?;
        if taken {
            return Err(subtask_create::op_conflict());
        }
    }
    Ok(())
}

async fn submit(
    State(app): State<App>,
    headers: HeaderMap,
    command: Result<Json<Command>, JsonRejection>,
) -> ResultApi<Json<Commit>> {
    // Cheap auth checks before taking SQLite's writer lock, then retry auth inside it
    // to serialize revocation against writes. A revoked token cannot even replay a receipt.
    {
        let mut db = app.pool.acquire().await?;
        authenticate(&mut db, &headers).await?;
    }
    let Json(command) = command.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::new(err.status(), "body_too_large", "Команда превышает 32 КиБ.")
        } else {
            ApiError::malformed("Не удалось прочитать команду JSON.")
        }
    })?;
    check_uuid(command.op_id)?;
    check_uuid(command.device_id)?;
    if command.protocol_version != PROTOCOL {
        return Err(ApiError::invalid("Версия протокола не поддерживается."));
    }
    let hash = digest(&serde_json::to_vec(&command).map_err(|_| ApiError::internal())?);
    let mut tx = app.pool.begin_with("BEGIN IMMEDIATE").await?;
    let actor = authenticate(&mut tx, &headers).await?;
    if !actor.scope.can_submit(&command.action) {
        return Err(ApiError::forbidden());
    }
    let op = command.op_id.to_string();
    let receipt = sqlx::query("SELECT request_hash, seq, task_json FROM receipts WHERE op_id = ?")
        .bind(&op)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(row) = receipt {
        if row.try_get::<Vec<u8>, _>("request_hash")? != hash {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "idempotency_mismatch",
                "Этот op_id уже принят для другой команды.",
            ));
        }
        let task =
            serde_json::from_str(row.try_get("task_json")?).map_err(|_| ApiError::internal())?;
        let seq = row.try_get("seq")?;
        tx.commit().await?;
        return Ok(Json(Commit {
            op_id: command.op_id,
            cursor: cursor(app.generation, seq),
            task,
        }));
    }

    check_other_journals(&mut tx, &op, Journal::Root).await?;
    let kind = command.action.kind();
    let task = apply_action(&mut tx, command.action).await?;
    let state = serde_json::to_string(&task).map_err(|_| ApiError::internal())?;
    let seq = sqlx::query("INSERT INTO changes (op_id, task_json) VALUES (?, ?)")
        .bind(&op)
        .bind(&state)
        .execute(&mut *tx)
        .await?
        .last_insert_rowid();
    sqlx::query("INSERT INTO receipts (op_id, request_hash, seq, task_json) VALUES (?, ?, ?, ?)")
        .bind(&op)
        .bind(hash.as_slice())
        .bind(seq)
        .bind(&state)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO audit (op_id, token_id, device_id, task_id, kind) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&op)
    .bind(actor.id.to_string())
    .bind(command.device_id.to_string())
    .bind(task.id.to_string())
    .bind(kind)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(Commit {
        op_id: command.op_id,
        cursor: cursor(app.generation, seq),
        task,
    }))
}

fn private_file(path: &FsPath) -> Result<(), AnyError> {
    // Never initialize an arbitrary existing project DB; app ID is checked below.
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err.into()),
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err("database path must be a regular file, not a symlink".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("database permissions must exclude group and other users (0600)".into());
        }
    }
    Ok(())
}

async fn open_database(path: &FsPath) -> Result<App, AnyError> {
    private_file(path)?;
    // Inspect without changing journal mode on a foreign SQLite file.
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(3))
        .pragma("trusted_schema", "OFF");
    {
        let test = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts.clone())
            .await?;
        let mut guard = test.begin_with("BEGIN IMMEDIATE").await?;
        let id: i64 = sqlx::query_scalar("PRAGMA application_id")
            .fetch_one(&mut *guard)
            .await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut *guard)
            .await?;
        if id == 0 && version == 0 {
            let used: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
            )
            .fetch_one(&mut *guard)
            .await?;
            if used != 0 {
                return Err("refusing to initialize an existing non-DayVector database".into());
            }
            sqlx::raw_sql(include_str!("../sql/001_init.sql"))
                .execute(&mut *guard)
                .await?;
            sqlx::raw_sql("PRAGMA application_id = 1146509617; PRAGMA user_version = 1")
                .execute(&mut *guard)
                .await?;
            sqlx::query("INSERT INTO server_meta (singleton, generation) VALUES (1, ?)")
                .bind(Uuid::new_v4().to_string())
                .execute(&mut *guard)
                .await?;
        } else if id != APP_ID || !(1..=5).contains(&version) {
            return Err("unsupported database type or schema version".into());
        }
        if version < 2 {
            sqlx::raw_sql(include_str!("../sql/002_calendar.sql"))
                .execute(&mut *guard)
                .await?;
            sqlx::raw_sql("PRAGMA user_version = 2")
                .execute(&mut *guard)
                .await?;
        }
        if version < 3 {
            sqlx::raw_sql(include_str!("../sql/003_task_parent.sql"))
                .execute(&mut *guard)
                .await?;
            sqlx::raw_sql("PRAGMA user_version = 3")
                .execute(&mut *guard)
                .await?;
        }
        guard.commit().await?;
        test.close().await;
    }

    let pool = SqlitePoolOptions::new()
        .max_connections(6)
        .acquire_timeout(Duration::from_secs(4))
        .connect_with(opts.journal_mode(SqliteJournalMode::Wal))
        .await?;
    let generation: String =
        sqlx::query_scalar("SELECT generation FROM server_meta WHERE singleton = 1")
            .fetch_one(&pool)
            .await?;
    let schema_version = sqlx::query_scalar("PRAGMA user_version").fetch_one(&pool).await?;
    Ok(App {
        pool,
        generation: Uuid::parse_str(&generation)?,
        hierarchy_fixture: false,
        subtask_create_read: false,
        subtask_plan: false,
        subtask_update: false,
        schema_version,
    })
}

async fn issue(path: &FsPath, label: &str, scope: Scope) -> Result<(), AnyError> {
    let label = label.trim();
    if label.is_empty() || label.len() > 80 || label.chars().any(char::is_control) {
        return Err("token label must be 1..80 bytes, no control characters".into());
    }
    let app = open_database(path).await?;
    let id = Uuid::new_v4();
    let token = format!(
        "dv1.{id}.{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    sqlx::query("INSERT INTO tokens (id, label, scope, secret_hash) VALUES (?, ?, ?, ?)")
        .bind(id.to_string())
        .bind(label)
        .bind(scope.value())
        .bind(digest(token.as_bytes()).as_slice())
        .execute(&app.pool)
        .await?;
    // One-time delivery to stdout. Neither the DB nor server logs receive the token.
    println!("{token}");
    app.pool.close().await;
    Ok(())
}

async fn revoke(path: &FsPath, id: Uuid) -> Result<(), AnyError> {
    let app = open_database(path).await?;
    let res = sqlx::query(
        "UPDATE tokens SET revoked_at = unixepoch() WHERE id = ? AND revoked_at IS NULL",
    )
    .bind(id.to_string())
    .execute(&app.pool)
    .await?;
    if res.rows_affected() != 1 {
        return Err("no active token with this ID".into());
    }
    app.pool.close().await;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => (),
                _ = tokio::signal::ctrl_c() => (),
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn serve_internal(path: &FsPath, addr: SocketAddr, fixture: bool, subtask_create_read: bool, subtask_plan: bool, subtask_update: bool) -> Result<(), AnyError> {
    if !addr.ip().is_loopback() {
        return Err("only a loopback address is allowed for this build".into());
    }
    #[cfg(debug_assertions)]
    let fresh = fixture && subtask_create::check_path(path).await?;
    let mut app = App { hierarchy_fixture: fixture, subtask_create_read, subtask_plan, subtask_update, ..open_database(path).await? };
    #[cfg(debug_assertions)]
    if fresh {
        subtask_create::prepare_fixture(&app).await?;
    }
    #[cfg(not(debug_assertions))]
    if fixture {
        return Err("fixture unavailable in release builds".into());
    }
    if subtask_create_read {
        subtask_create::prepare_production(&app).await?;
        app.schema_version = if subtask_plan { 5 } else { app.schema_version.max(4) };
    }
    let router = Router::new()
        .route("/v1/meta", get(meta))
        .route("/v1/tasks", get(list_tasks))
        .route("/v1/tasks/{id}", get(get_task))
        .route("/v1/changes", get(changes))
        .route("/v1/days/{date}", get(calendar::read_day))
        .route("/v1/commands", post(submit));
    let router = if subtask_create_read {
        router.route("/v1/subtasks", get(subtask_create::changes).post(subtask_create::create))
    } else {
        router
    };
    let router = if subtask_update {
        router.route("/v1/subtasks/updates/{generation}",
            get(subtask_update::changes).post(subtask_update::submit))
    } else { router };
    #[cfg(debug_assertions)]
    let router = if fixture { router.route("/v1/fixture/hierarchy", get(subtask_create::changes).post(subtask_create::create)) } else { router };
    let router = router
        .layer(axum::middleware::map_response(|mut reply: Response| async move {
            reply.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
            reply
        }))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::SERVICE_UNAVAILABLE,
            Duration::from_secs(10),
        ))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("READY {}", listener.local_addr()?);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn run() -> Result<(), AnyError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, db, address] if cmd == "serve" => serve_internal(FsPath::new(db), address.parse()?, false, false, false, false).await,
        [cmd, db, address, flag] if cmd == "serve" && flag == "--enable-subtask-create-read" => {
            serve_internal(FsPath::new(db), address.parse()?, false, true, false, false).await
        }
        [cmd, db, address, flag] if cmd == "serve" && flag == "--enable-subtask-plan" => {
            serve_internal(FsPath::new(db), address.parse()?, false, true, true, false).await
        }
        [cmd, db, address, flag] if cmd == "serve" && flag == "--enable-subtask-update" => {
            serve_internal(FsPath::new(db), address.parse()?, false, true, true, true).await
        }
        #[cfg(debug_assertions)]
        [cmd, db, address] if cmd == "serve-hierarchy-fixture" => {
            serve_internal(FsPath::new(db), address.parse()?, true, false, false, false).await
        }
        [cmd, db, scope, label] if cmd == "issue-token" => {
            issue(FsPath::new(db), label, Scope::parse(scope).ok_or("invalid token scope")?).await
        }
        [cmd, db, id] if cmd == "revoke-token" => revoke(FsPath::new(db), Uuid::parse_str(id)?).await,
        _ => Err("usage: dayvector-server serve DB {loopback:PORT} [--enable-subtask-create-read|--enable-subtask-plan|--enable-subtask-update] | issue-token DB {replica|read|limited-write} LABEL | revoke-token DB TOKEN_ID".into()),
    }
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("DayVector server: {err}");
        std::process::exit(1);
    }
}
