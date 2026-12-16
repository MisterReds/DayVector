use super::{check_uuid, lookup, valid_title, ApiError, App, ResultApi, Task, TaskStatus};
use axum::{
    extract::{rejection::QueryRejection, Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Datelike, Days, Duration, NaiveDate, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use planner_domain::TimeSpan;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{sqlite::SqliteRow, Row, SqliteConnection};
use uuid::Uuid;

const MAX_BLOCKS: i64 = 16;
const MAX_CHECKLIST: i64 = 48;
const MAX_DAY_ITEMS: i64 = 250;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Deadline {
    Date {
        date: String,
    },
    DateTime {
        at_utc: String,
        display_tzid: String,
    },
}

pub(super) fn supplied<'de, T: serde::de::DeserializeOwned, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(d)
}

fn date(value: &str) -> ResultApi<NaiveDate> {
    let parse = || ApiError::invalid("Дата должна иметь формат ГГГГ-ММ-ДД.");
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| parse())?;
    if date.to_string() != value || !(1..=9999).contains(&date.year()) {
        return Err(parse());
    }
    Ok(date)
}

fn timezone(value: &str) -> ResultApi<Tz> {
    if value.len() > 80 {
        return Err(ApiError::invalid(
            "Неверный идентификатор часового пояса IANA.",
        ));
    }
    value
        .parse()
        .map_err(|_| ApiError::invalid("Неверный идентификатор часового пояса IANA."))
}

fn moment(value: &str) -> ResultApi<i64> {
    let invalid = || ApiError::invalid("Нужно время UTC в RFC 3339 с точностью до секунды.");
    let at = DateTime::parse_from_rfc3339(value).map_err(|_| invalid())?;
    if at.offset().local_minus_utc() != 0
        || at.timestamp_subsec_nanos() != 0
        || !(1..=9999).contains(&at.year())
    {
        return Err(invalid());
    }
    Ok(at.timestamp())
}

fn wire_moment(seconds: i64) -> ResultApi<String> {
    Ok(DateTime::<Utc>::from_timestamp(seconds, 0)
        .ok_or_else(ApiError::internal)?
        .to_rfc3339_opts(SecondsFormat::Secs, true))
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(super) struct Block {
    id: Uuid,
    task_id: Uuid,
    version: i64,
    start_utc: String,
    end_utc: String,
    display_tzid: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(super) struct CheckItem {
    id: Uuid,
    task_id: Uuid,
    version: i64,
    title: String,
    done: bool,
    position: u16,
}

fn row_uuid(row: &SqliteRow, name: &str) -> ResultApi<Uuid> {
    Uuid::parse_str(row.try_get(name)?).map_err(|_| ApiError::internal())
}

fn block_row(row: &SqliteRow) -> ResultApi<Block> {
    Ok(Block {
        id: row_uuid(row, "id")?,
        task_id: row_uuid(row, "task_id")?,
        version: row.try_get("version")?,
        start_utc: wire_moment(row.try_get("start_utc")?)?,
        end_utc: wire_moment(row.try_get("end_utc")?)?,
        display_tzid: row.try_get("display_tzid")?,
    })
}

fn item_row(row: &SqliteRow) -> ResultApi<CheckItem> {
    Ok(CheckItem {
        id: row_uuid(row, "id")?,
        task_id: row_uuid(row, "task_id")?,
        version: row.try_get("version")?,
        title: row.try_get("title")?,
        done: row.try_get("done")?,
        position: u16::try_from(row.try_get::<i64, _>("position")?)
            .map_err(|_| ApiError::internal())?,
    })
}

pub(super) async fn fill_card(db: &mut SqliteConnection, task: &mut Task) -> ResultApi<()> {
    let task_id = task.id.to_string();
    task.time_blocks = sqlx::query(
        "SELECT * FROM blocks WHERE task_id = ? AND deleted = 0 ORDER BY start_utc, id",
    )
    .bind(&task_id)
    .fetch_all(&mut *db)
    .await?
    .iter()
    .map(block_row)
    .collect::<ResultApi<_>>()?;
    task.checklist = sqlx::query(
        "SELECT * FROM checklist WHERE task_id = ? AND deleted = 0 ORDER BY position, id",
    )
    .bind(&task_id)
    .fetch_all(db)
    .await?
    .iter()
    .map(item_row)
    .collect::<ResultApi<_>>()?;
    Ok(())
}

pub(super) fn normalize_deadline(wire: Option<Deadline>) -> ResultApi<Option<Deadline>> {
    Ok(match wire {
        Some(Deadline::Date { date: value }) => Some(Deadline::Date {
            date: date(&value)?.to_string(),
        }),
        Some(Deadline::DateTime {
            at_utc,
            display_tzid,
        }) => Some(Deadline::DateTime {
            at_utc: wire_moment(moment(&at_utc)?)?,
            display_tzid: timezone(&display_tzid)?.name().to_owned(),
        }),
        None => None,
    })
}

pub(super) async fn set_deadline(
    db: &mut SqliteConnection,
    task_id: Uuid,
    expected_version: i64,
    wire: Option<Deadline>,
) -> ResultApi<Task> {
    let mut task = required_task(db, task_id).await?;
    if expected_version <= 0 {
        return Err(ApiError::invalid("Нужна положительная версия задачи."));
    }
    if task.version != expected_version {
        return Err(ApiError::version(task));
    }
    let deadline = normalize_deadline(wire)?;
    task.version = task.version.checked_add(1).ok_or_else(ApiError::internal)?;
    let payload = deadline
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| ApiError::internal())?;
    sqlx::query("UPDATE tasks SET deadline_json = ?, version = ? WHERE id = ? AND version = ?")
        .bind(payload)
        .bind(task.version)
        .bind(task.id.to_string())
        .bind(expected_version)
        .execute(db)
        .await?;
    task.deadline = deadline;
    Ok(task)
}

async fn required_task(db: &mut SqliteConnection, id: Uuid) -> ResultApi<Task> {
    lookup(db, check_uuid(id)?)
        .await?
        .ok_or_else(ApiError::missing)
}

async fn reload_card(db: &mut SqliteConnection, mut task: Task) -> ResultApi<Task> {
    fill_card(db, &mut task).await?;
    Ok(task)
}

fn expected_value(expected: Option<i64>) -> ResultApi<()> {
    if expected.is_some_and(|n| n <= 0) {
        return Err(ApiError::invalid(
            "Ожидаемая версия должна быть положительной.",
        ));
    }
    Ok(())
}

fn check_child(
    child: &SqliteRow,
    task_id: Uuid,
    expected: Option<i64>,
    current: impl Serialize,
    entity_type: &'static str,
) -> ResultApi<i64> {
    if row_uuid(child, "task_id")? != task_id {
        return Err(ApiError::missing());
    }
    let row_version = child.try_get::<i64, _>("version")?;
    if child.try_get::<bool, _>("deleted")? {
        let mut err = ApiError::new(
            StatusCode::CONFLICT,
            "target_deleted",
            "Запись уже удалена.",
        );
        err.details = Some(Box::new(
            json!({ "entity_type": entity_type, "version": row_version }),
        ));
        return Err(err);
    }
    if expected != Some(row_version) {
        let mut err = ApiError::new(
            StatusCode::CONFLICT,
            "version_conflict",
            "Запись изменилась. Проверьте текущую версию.",
        );
        err.details = Some(Box::new(
            json!({ "entity_type": entity_type, "current": current }),
        ));
        return Err(err);
    }
    row_version.checked_add(1).ok_or_else(ApiError::internal)
}

pub(super) struct BlockWrite {
    pub task_id: Uuid,
    pub block_id: Uuid,
    pub expected_version: Option<i64>,
    pub start_utc: String,
    pub end_utc: String,
    pub display_tzid: String,
}

pub(super) async fn put_block(db: &mut SqliteConnection, input: BlockWrite) -> ResultApi<Task> {
    let task = required_task(db, input.task_id).await?;
    store_block(db, &task, input).await?;
    reload_card(db, task).await
}

async fn store_block(db: &mut SqliteConnection, task: &Task, input: BlockWrite) -> ResultApi<()> {
    let id = check_uuid(input.block_id)?.to_string();
    expected_value(input.expected_version)?;
    let span = TimeSpan::new(moment(&input.start_utc)?, moment(&input.end_utc)?)
        .map_err(ApiError::invalid)?;
    let tz = timezone(&input.display_tzid)?;
    let row = sqlx::query("SELECT * FROM blocks WHERE id = ?")
        .bind(&id)
        .fetch_optional(&mut *db)
        .await?;
    if let Some(row) = row {
        let version = check_child(
            &row,
            task.id,
            input.expected_version,
            block_row(&row)?,
            "time_block",
        )?;
        sqlx::query("UPDATE blocks SET version = ?, start_utc = ?, end_utc = ?, display_tzid = ? WHERE id = ?")
            .bind(version).bind(span.start_utc()).bind(span.end_utc()).bind(tz.name()).bind(&id)
            .execute(&mut *db).await?;
    } else {
        if input.expected_version.is_some() {
            return Err(ApiError::missing());
        }
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM blocks WHERE task_id = ? AND deleted = 0")
                .bind(task.id.to_string())
                .fetch_one(&mut *db)
                .await?;
        if n >= MAX_BLOCKS {
            return Err(ApiError::invalid(
                "К задаче можно добавить не более 16 блоков.",
            ));
        }
        sqlx::query("INSERT INTO blocks (id,task_id,version,start_utc,end_utc,display_tzid) VALUES (?,?,1,?,?,?)")
            .bind(&id).bind(task.id.to_string()).bind(span.start_utc()).bind(span.end_utc()).bind(tz.name())
            .execute(&mut *db).await?;
    }
    Ok(())
}

pub(super) async fn delete_block(
    db: &mut SqliteConnection,
    task_id: Uuid,
    block_id: Uuid,
    expected_version: i64,
) -> ResultApi<Task> {
    let task = required_task(db, task_id).await?;
    expected_value(Some(expected_version))?;
    let id = check_uuid(block_id)?.to_string();
    let row = sqlx::query("SELECT * FROM blocks WHERE id = ?")
        .bind(&id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(ApiError::missing)?;
    let version = check_child(
        &row,
        task.id,
        Some(expected_version),
        block_row(&row)?,
        "time_block",
    )?;
    sqlx::query("UPDATE blocks SET deleted = 1, version = ? WHERE id = ?")
        .bind(version)
        .bind(id)
        .execute(&mut *db)
        .await?;
    reload_card(db, task).await
}

pub(super) struct ItemWrite {
    pub task_id: Uuid,
    pub item_id: Uuid,
    pub expected_version: Option<i64>,
    pub title: String,
    pub done: bool,
    pub position: u16,
}

pub(super) async fn put_item(db: &mut SqliteConnection, input: ItemWrite) -> ResultApi<Task> {
    let task = required_task(db, input.task_id).await?;
    store_item(db, &task, input).await?;
    reload_card(db, task).await
}

async fn store_item(db: &mut SqliteConnection, task: &Task, input: ItemWrite) -> ResultApi<()> {
    let id = check_uuid(input.item_id)?.to_string();
    let title = valid_title(&input.title)?;
    expected_value(input.expected_version)?;
    let row = sqlx::query("SELECT * FROM checklist WHERE id = ?")
        .bind(&id)
        .fetch_optional(&mut *db)
        .await?;
    if let Some(row) = row {
        let version = check_child(
            &row,
            task.id,
            input.expected_version,
            item_row(&row)?,
            "checklist_item",
        )?;
        sqlx::query(
            "UPDATE checklist SET version = ?, title = ?, done = ?, position = ? WHERE id = ?",
        )
        .bind(version)
        .bind(title)
        .bind(input.done)
        .bind(i64::from(input.position))
        .bind(&id)
        .execute(&mut *db)
        .await?;
    } else {
        if input.expected_version.is_some() {
            return Err(ApiError::missing());
        }
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM checklist WHERE task_id = ? AND deleted = 0")
                .bind(task.id.to_string())
                .fetch_one(&mut *db)
                .await?;
        if n >= MAX_CHECKLIST {
            return Err(ApiError::invalid(
                "К задаче можно добавить не более 48 пунктов.",
            ));
        }
        sqlx::query(
            "INSERT INTO checklist (id,task_id,version,title,done,position) VALUES (?,?,1,?,?,?)",
        )
        .bind(&id)
        .bind(task.id.to_string())
        .bind(title)
        .bind(input.done)
        .bind(i64::from(input.position))
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

pub(super) async fn delete_item(
    db: &mut SqliteConnection,
    task_id: Uuid,
    item_id: Uuid,
    expected_version: i64,
) -> ResultApi<Task> {
    let task = required_task(db, task_id).await?;
    expected_value(Some(expected_version))?;
    let id = check_uuid(item_id)?.to_string();
    let row = sqlx::query("SELECT * FROM checklist WHERE id = ?")
        .bind(&id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(ApiError::missing)?;
    let version = check_child(
        &row,
        task.id,
        Some(expected_version),
        item_row(&row)?,
        "checklist_item",
    )?;
    sqlx::query("UPDATE checklist SET deleted = 1, version = ? WHERE id = ?")
        .bind(version)
        .bind(id)
        .execute(&mut *db)
        .await?;
    reload_card(db, task).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DayQuery {
    tz: String,
}

#[derive(Serialize)]
struct DayDeadline {
    task_id: Uuid,
    title: String,
    status: TaskStatus,
    deadline: Deadline,
}

#[derive(Serialize)]
pub(super) struct Day {
    date: String,
    tz: String,
    start_utc: String,
    end_utc: String,
    time_blocks: Vec<Block>,
    deadlines: Vec<DayDeadline>,
}

fn day_start(tz: Tz, date: NaiveDate) -> ResultApi<i64> {
    let midnight = date.and_hms_opt(0, 0, 0).ok_or_else(ApiError::internal)?;
    if let Some(at) = tz.from_local_datetime(&midnight).earliest() {
        return Ok(at.timestamp());
    }
    // Nonexistent midnight (including an entirely skipped calendar date).
    // Search in seconds so historical transitions not aligned to minutes work.
    for second in 1..=86_400 {
        let at = midnight + Duration::seconds(second);
        if let Some(valid) = tz.from_local_datetime(&at).earliest() {
            return Ok(valid.timestamp());
        }
    }
    Err(ApiError::invalid(
        "Не удалось определить начало дня в выбранной зоне.",
    ))
}

pub(super) async fn read_day(
    State(app): State<App>,
    headers: HeaderMap,
    Path(value): Path<String>,
    query: Result<Query<DayQuery>, QueryRejection>,
) -> ResultApi<Json<Day>> {
    let mut tx = app.pool.begin().await?;
    super::authenticate(&mut tx, &headers).await?;
    let Query(query) =
        query.map_err(|_| ApiError::malformed("Укажите часовой пояс в параметре tz."))?;
    let day = date(&value)?;
    let tomorrow = day
        .checked_add_days(Days::new(1))
        .filter(|d| d.year() <= 9999)
        .ok_or_else(|| ApiError::invalid("Дата за пределами диапазона расписания."))?;
    let tz = timezone(&query.tz)?;
    let start = day_start(tz, day)?;
    let end = day_start(tz, tomorrow)?;
    let start_utc = wire_moment(start)?;
    let end_utc = wire_moment(end)?;
    let time_blocks = sqlx::query(
        "SELECT * FROM blocks WHERE deleted = 0
         AND EXISTS(SELECT 1 FROM tasks WHERE tasks.id = blocks.task_id AND parent_id IS NULL)
         AND ? < ? AND start_utc < ? AND end_utc > ?
         ORDER BY start_utc, id LIMIT ?",
    )
    .bind(start)
    .bind(end)
    .bind(end)
    .bind(start)
    .bind(MAX_DAY_ITEMS + 1)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(block_row)
    .collect::<ResultApi<Vec<_>>>()?;
    let ds = sqlx::query(
        "SELECT id, title, status, deadline_json FROM tasks
         WHERE parent_id IS NULL AND deadline_json IS NOT NULL
         AND ((json_extract(deadline_json, '$.kind') = 'date' AND json_extract(deadline_json, '$.date') = ?)
              OR (? < ? AND json_extract(deadline_json, '$.kind') = 'date_time'
                  AND json_extract(deadline_json, '$.at_utc') >= ? AND json_extract(deadline_json, '$.at_utc') < ?))
         ORDER BY id LIMIT ?"
    )
    .bind(&value).bind(start).bind(end).bind(&start_utc).bind(&end_utc).bind(MAX_DAY_ITEMS + 1)
    .fetch_all(&mut *tx).await?;
    tx.commit().await?;
    if time_blocks.len() > MAX_DAY_ITEMS as usize || ds.len() > MAX_DAY_ITEMS as usize {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "day_too_large",
            "Слишком много записей для представления дня.",
        ));
    }
    let deadlines = ds
        .iter()
        .map(|row| {
            Ok(DayDeadline {
                task_id: row_uuid(row, "id")?,
                title: row.try_get("title")?,
                status: TaskStatus::parse(row.try_get("status")?)?,
                deadline: serde_json::from_str(row.try_get("deadline_json")?)
                    .map_err(|_| ApiError::internal())?,
            })
        })
        .collect::<ResultApi<_>>()?;
    Ok(Json(Day {
        date: value,
        tz: tz.name().to_owned(),
        start_utc,
        end_utc,
        time_blocks,
        deadlines,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_days_can_have_different_lengths() {
        let berlin = timezone("Europe/Berlin").unwrap();
        for (day, seconds) in [("2026-03-29", 23 * 3600), ("2026-10-25", 25 * 3600)] {
            let day = date(day).unwrap();
            let tomorrow = day.succ_opt().unwrap();
            assert_eq!(
                day_start(berlin, tomorrow).unwrap() - day_start(berlin, day).unwrap(),
                seconds
            );
        }
        let apia = timezone("Pacific/Apia").unwrap();
        assert_eq!(
            day_start(apia, date("2011-12-30").unwrap()).unwrap(),
            day_start(apia, date("2011-12-31").unwrap()).unwrap()
        );
    }

    #[test]
    fn invalid_dates_and_non_utc_instants_rejected() {
        assert!(date("2026-02-29").is_err());
        assert!(date("2026-3-02").is_err());
        assert!(moment("2026-12-02T09:00:00+03:00").is_err());
        assert!(moment("2026-12-02T09:00:00.100Z").is_err());
        assert_eq!(
            wire_moment(moment("2026-12-02T09:00:00+00:00").unwrap()).unwrap(),
            "2026-12-02T09:00:00Z"
        );
        assert!(timezone("Mars/Olympus").is_err());
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InitialSubtask {
    #[serde(default)]
    deadline: Option<Deadline>,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    time_blocks: Vec<InitialBlock>,
    #[serde(default)]
    checklist: Vec<InitialCheck>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitialBlock {
    id: Uuid,
    start_utc: String,
    end_utc: String,
    display_tzid: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitialCheck {
    id: Uuid,
    title: String,
    #[serde(default)]
    done: bool,
}

pub(super) async fn initialize_subtask(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task: &mut Task,
    draft: InitialSubtask,
) -> ResultApi<()> {
    if draft.time_blocks.len() > MAX_BLOCKS as usize || draft.checklist.len() > MAX_CHECKLIST as usize {
        return Err(ApiError::invalid("Слишком много блоков времени или пунктов чек-листа."));
    }
    let deadline = normalize_deadline(draft.deadline)?;
    let payload = deadline.as_ref().map(serde_json::to_string).transpose().map_err(|_| ApiError::internal())?;
    let status = if draft.done { TaskStatus::Done } else { TaskStatus::Open };
    let id = task.id.to_string();
    sqlx::query("UPDATE tasks SET status=?,deadline_json=? WHERE id=?")
        .bind(status.value()).bind(payload).bind(&id).execute(&mut **tx).await?;
    for block in draft.time_blocks {
        let block_id = check_uuid(block.id)?.to_string();
        let span = TimeSpan::new(moment(&block.start_utc)?, moment(&block.end_utc)?).map_err(ApiError::invalid)?;
        let tz = timezone(&block.display_tzid)?;
        let result = sqlx::query("INSERT INTO blocks(id,task_id,version,start_utc,end_utc,display_tzid) VALUES(?,?,1,?,?,?)")
            .bind(block_id).bind(&id).bind(span.start_utc()).bind(span.end_utc()).bind(tz.name())
            .execute(&mut **tx).await;
        ensure_initial_id(result)?;
    }
    for (position, item) in draft.checklist.into_iter().enumerate() {
        let item_id = check_uuid(item.id)?.to_string();
        let title = valid_title(&item.title)?;
        let result = sqlx::query("INSERT INTO checklist(id,task_id,version,title,done,position) VALUES(?,?,1,?,?,?)")
            .bind(item_id).bind(&id).bind(title).bind(item.done).bind(position as i64)
            .execute(&mut **tx).await;
        ensure_initial_id(result)?;
    }
    task.status = status;
    task.deadline = deadline;
    fill_card(tx,task).await
}

fn ensure_initial_id(result: Result<sqlx::sqlite::SqliteQueryResult, sqlx::Error>) -> ResultApi<()> {
    match result {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Err(ApiError::new(
            StatusCode::CONFLICT, "plan_id_exists", "Идентификатор блока или пункта уже существует.")),
        Err(err) => Err(err.into()),
    }
}

// Only the versioned child endpoint can mutate these rows. One card CAS covers
// the entire plan. Preserve nested identities and tombstones; never reparent.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Replacement {
    #[serde(deserialize_with = "supplied")]
    deadline: Option<Deadline>,
    done: bool,
    time_blocks: Vec<InitialBlock>,
    checklist: Vec<ReplacementCheck>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplacementCheck {
    id: Uuid,
    title: String,
    done: bool,
}

pub(super) async fn replace_plan(
    db: &mut SqliteConnection,
    task: &mut Task,
    plan: Replacement,
) -> ResultApi<()> {
    use std::collections::HashSet;
    let blocks: HashSet<_> = plan.time_blocks.iter().map(|b| b.id).collect();
    let checks: HashSet<_> = plan.checklist.iter().map(|c| c.id).collect();
    if blocks.len() != plan.time_blocks.len() || checks.len() != plan.checklist.len()
        || blocks.len() > MAX_BLOCKS as usize || checks.len() > MAX_CHECKLIST as usize
    {
        return Err(ApiError::invalid("Повтор UUID или слишком много элементов."));
    }
    task.deadline = normalize_deadline(plan.deadline)?;
    task.status = if plan.done { TaskStatus::Done } else { TaskStatus::Open };
    for old in task.time_blocks.iter().filter(|b| !blocks.contains(&b.id)) {
        sqlx::query("UPDATE blocks SET deleted=1,version=version+1 WHERE id=? AND task_id=?")
            .bind(old.id.to_string()).bind(task.id.to_string()).execute(&mut *db).await?;
    }
    for old in task.checklist.iter().filter(|c| !checks.contains(&c.id)) {
        sqlx::query("UPDATE checklist SET deleted=1,version=version+1 WHERE id=? AND task_id=?")
            .bind(old.id.to_string()).bind(task.id.to_string()).execute(&mut *db).await?;
    }
    for b in plan.time_blocks {
        let old = task.time_blocks.iter().find(|v| v.id == b.id);
        if old.is_some_and(|v| v.start_utc == b.start_utc && v.end_utc == b.end_utc && v.display_tzid == b.display_tzid) {
            continue;
        }
        store_block(db, task, BlockWrite {
            task_id: task.id, block_id: b.id, expected_version: old.map(|v| v.version),
            start_utc: b.start_utc, end_utc: b.end_utc, display_tzid: b.display_tzid,
        }).await?;
    }
    for (index, c) in plan.checklist.into_iter().enumerate() {
        let old = task.checklist.iter().find(|v| v.id == c.id);
        let position = index as u16;
        if old.is_some_and(|v| v.position == position && v.title == c.title && v.done == c.done) {
            continue;
        }
        store_item(db, task, ItemWrite {
            task_id: task.id, item_id: c.id, expected_version: old.map(|v| v.version),
            title: c.title, done: c.done, position,
        }).await?;
    }
    fill_card(db, task).await
}
