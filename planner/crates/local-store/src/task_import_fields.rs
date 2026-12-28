use super::{col, key, Table, Value, R};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use std::{collections::HashMap, sync::atomic::AtomicBool};
pub(super) type LocalTime = fn(&str) -> Option<i64>;
pub(super) fn utc(input: &str) -> Option<i64> {
    Some(
        NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M")
            .ok()?
            .and_utc()
            .timestamp(),
    )
}
pub(super) fn field(row: &[Value], idx: Option<usize>) -> &Value {
    idx.and_then(|i| row.get(i)).unwrap_or(&Value::Null)
}
pub(super) fn text(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|v| !v.is_empty())
}
pub(super) fn id(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        Value::String(_) => text(v)
            .filter(|s| s.len() <= 256 && !s.chars().any(char::is_control))
            .map(str::to_owned),
        _ => None,
    }
}
pub(super) fn missing(v: &Value) -> bool {
    v.is_null()
        || v.as_i64() == Some(0)
        || matches!(v.as_str().map(str::trim), Some("" | "0" | "null" | "NULL"))
}
pub(super) fn flag(v: &Value) -> Option<bool> {
    if missing(v) {
        return Some(false);
    }
    if let Some(b) = v.as_bool() {
        return Some(b);
    }
    if let Some(n) = v.as_i64() {
        return match n {
            1 => Some(true),
            0 => Some(false),
            _ => None,
        };
    }
    if text(v)?.starts_with('-') {
        return None;
    }
    match key(text(v)?).as_str() {
        "1" | "true" | "yes" | "done" | "complete" | "completed" | "finished" | "closed"
        | "checked" | "да" | "готово" | "выполнено" | "завершено" => {
            Some(true)
        }
        "0"
        | "false"
        | "no"
        | "open"
        | "active"
        | "inprogress"
        | "pending"
        | "todo"
        | "new"
        | "incomplete"
        | "нет"
        | "открыто"
        | "вработе"
        | "невыполнено" => Some(false),
        _ => None,
    }
}
pub(super) fn deleted(v: &Value) -> bool {
    !missing(v) && flag(v) != Some(false)
}

/// Epoch s/ms/us/ns and explicit offsets keep their absolute instant. A local
/// wall time uses the phone's calendar, including DST validation. For a date
/// without a clock only a deadline is inferred, at the end of the local day.
pub(super) fn date(v: &Value, local: LocalTime, deadline: bool) -> Option<i64> {
    if missing(v) {
        return None;
    }
    let valid = |n: i64| (946_598_400..4_102_488_000).contains(&n);
    let n = v.as_i64().or_else(|| text(v)?.parse::<i64>().ok());
    if let Some(n) = n {
        for div in [1, 1000, 1_000_000, 1_000_000_000] {
            let sec = n / div;
            if valid(sec) {
                return Some(sec);
            }
        }
    }
    let compact;
    let s = if let Some(n) = v
        .as_i64()
        .filter(|n| deadline && (20000101..=20991231).contains(n))
    {
        compact = n.to_string();
        &compact
    } else {
        text(v)?
    };
    if s.len() > 64 || !s.is_ascii() {
        return None;
    }
    if let Ok(n) = DateTime::parse_from_rfc3339(s) {
        return valid(n.timestamp()).then_some(n.timestamp());
    }
    if let Ok(n) = DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f%:z") {
        return valid(n.timestamp()).then_some(n.timestamp());
    }
    let parse = s.replace('T', " ");
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M", "%d.%m.%Y %H:%M"] {
        if let Ok(at) = NaiveDateTime::parse_from_str(&parse, fmt) {
            return local(&at.format("%Y-%m-%d %H:%M").to_string()).filter(|n| valid(*n));
        }
    }
    if deadline {
        for fmt in ["%Y-%m-%d", "%d.%m.%Y", "%Y%m%d"] {
            if let Ok(d) = NaiveDate::parse_from_str(s, fmt) {
                return local(&d.format("%Y-%m-%d 23:59").to_string()).filter(|n| valid(*n));
            }
        }
    }
    None
}
const TITLES: &[&str] = &[
    "title",
    "tasktitle",
    "todotitle",
    "ztitle",
    "name",
    "taskname",
    "zname",
    "summary",
    "content",
    "text",
    "название",
    "заголовок",
    "subject",
    "tasktext",
    "todo",
    "task",
    "задача",
];
const DONE: &[&str] = &[
    "done",
    "isdone",
    "completed",
    "zcompleted",
    "ziscompleted",
    "iscompleted",
    "iscomplete",
    "complete",
    "finished",
    "isfinished",
    "checked",
    "ischecked",
    "isclosed",
    "closed",
    "isfinishedtask",
    "выполнено",
    "завершено",
];
const DUE: &[&str] = &[
    "deadlineutc",
    "dueutc",
    "deadline",
    "deadlineat",
    "duedate",
    "zduedate",
    "taskdeadline",
    "dueon",
    "duedatetime",
    "duetime",
    "dueat",
    "due",
    "datetodo",
    "срок",
    "дедлайн",
];
const PARENT: &[&str] = &[
    "parentid",
    "parenttaskid",
    "parentuuid",
    "parenttaskuuid",
    "parent",
    "parenttask",
    "zparenttask",
    "родитель",
];
const PROJECT: &[&str] = &[
    "projectid",
    "projectuuid",
    "zproject",
    "listid",
    "folderid",
    "categoryid",
    "project",
    "list",
    "category",
    "проект",
];
const DONE_AT: &[&str] = &[
    "completedat",
    "completiondate",
    "completeddate",
    "finishedat",
    "donedate",
    "closedat",
    "donetime",
    "completiontime",
    "completedtime",
];
const DELETED: &[&str] = &[
    "deleted",
    "isdeleted",
    "zisdeleted",
    "istrashed",
    "intrash",
    "isremoved",
    "removed",
    "isindustbin",
    "isintrash",
    "trashed",
    "удалено",
];
const DELETED_AT: &[&str] = &[
    "deletedat",
    "removedat",
    "trashedat",
    "deleteddate",
    "deletiondate",
    "deletedtime",
];
pub(super) fn choose<'a>(tables: &[&'a Table]) -> R<&'a Table> {
    let mut candidates = Vec::new();
    for &t in tables {
        let name = key(&t.name);
        let priority = match name.as_str() {
            "task" | "tasks" | "задачи" | "задача" => 60,
            "taskentity"
            | "taskentities"
            | "tasktable"
            | "tbltasks"
            | "taskitem"
            | "taskitems"
            | "todo"
            | "todos"
            | "todoitems"
            | "todotasks"
            | "todotask"
            | "taskmodel"
            | "taskdata"
            | "taskrecords"
            | "todoentity"
            | "tbltodo"
            | "todolistitems"
            | "tbtasks"
            | "usertasks"
            | "ztask"
            | "таблицазадач" => 50,
            _ if name.contains("task")
                && ![
                    "history",
                    "tag",
                    "link",
                    "log",
                    "comment",
                    "remind",
                    "track",
                    "sync",
                    "subtask",
                    "delete",
                    "trash",
                    "archive",
                    "checklist",
                    "template",
                    "relation",
                    "repeat",
                ]
                .iter()
                .any(|s| name.contains(s)) =>
            {
                10
            }
            _ => 0,
        };
        let signals = [DONE, DUE, PARENT, PROJECT, DONE_AT]
            .iter()
            .filter(|s| col(t, s).is_some())
            .count();
        if col(t, TITLES).is_none() || (priority < 50 && (signals < 2 || priority == 0)) {
            continue;
        }
        if t.row_count()? > 0 {
            candidates.push((priority + signals, t));
        }
    }
    candidates.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let &(score, t) = candidates
        .first()
        .ok_or("Не нашёл непустую таблицу задач с названиями. Проверь структуру в «Обзоре».")?;
    if candidates.get(1).is_some_and(|(s, _)| *s == score) {
        return Err("В файле несколько равнозначных таблиц задач. Открой одну базу отдельно.");
    }
    Ok(t)
}
#[derive(Default)]
pub(super) struct Mapping {
    pub id: Option<usize>,
    pub title: usize,
    pub body: Option<usize>,
    pub done: Option<usize>,
    pub done_time: Option<usize>,
    pub status: Option<usize>,
    pub deleted: Option<usize>,
    pub deleted_time: Option<usize>,
    pub due: Option<usize>,
    pub start: Option<usize>,
    pub end: Option<usize>,
    pub minutes: Option<usize>,
    pub parent: Option<usize>,
    pub project: Option<usize>,
    pub literal_project: bool,
    pub project_name: Option<usize>,
    pub tags: Option<usize>,
}
impl Mapping {
    pub fn new(t: &Table) -> R<Self> {
        Self::detect(t, None)
    }
    fn detect(t: &Table, title: Option<usize>) -> R<Self> {
        Ok(Self {
            id: col(
                t,
                &[
                    "id", "taskid", "uuid", "taskuuid", "uid", "key", "zpk", "guid",
                ],
            ),
            title: title
                .or_else(|| col(t, TITLES))
                .ok_or("В таблице нет названия задачи.")?,
            body: col(
                t,
                &[
                    "description",
                    "bodymd",
                    "body",
                    "notes",
                    "note",
                    "details",
                    "taskdescription",
                    "описание",
                    "заметка",
                    "memo",
                    "tasknote",
                    "desc",
                ],
            ),
            done: col(t, DONE),
            done_time: col(t, DONE_AT),
            status: col(t, &["status", "taskstatus", "state", "статус"]),
            deleted: col(t, DELETED),
            deleted_time: col(t, DELETED_AT),
            due: col(t, DUE),
            start: col(
                t,
                &[
                    "startutc",
                    "startat",
                    "startdate",
                    "starttime",
                    "startdatetime",
                    "scheduledstart",
                    "start",
                    "начало",
                ],
            ),
            end: col(
                t,
                &[
                    "endutc",
                    "endat",
                    "enddate",
                    "endtime",
                    "enddatetime",
                    "scheduledend",
                    "end",
                    "окончание",
                ],
            ),
            minutes: col(
                t,
                &[
                    "durationminutes",
                    "durationmin",
                    "minutes",
                    "lengthminutes",
                    "длительностьмин",
                ],
            ),
            parent: col(t, PARENT),
            project: col(t, PROJECT),
            literal_project: col(t, PROJECT).is_some_and(|i| {
                matches!(
                    key(&t.columns[i]).as_str(),
                    "project" | "list" | "category" | "проект"
                )
            }),
            project_name: col(
                t,
                &[
                    "projectname",
                    "projecttitle",
                    "listname",
                    "foldername",
                    "categoryname",
                    "названиепроекта",
                ],
            ),
            tags: col(t, &["tags", "tag", "tagnames", "labels", "теги"]),
        })
    }
}
/// Only columns from the same selected, redacted projection are addressable.
/// No expressions, arbitrary joins, row contents or paths in a mapping.
#[derive(serde::Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct ColumnMap {
    pub table: usize,
    title: String,
    id: Option<String>,
    body: Option<String>,
    parent: Option<String>,
    done: Option<String>,
    deleted: Option<String>,
    deadline: Option<String>,
    start: Option<String>,
    end: Option<String>,
    minutes: Option<String>,
    project: Option<String>,
    tags: Option<String>,
}
impl Mapping {
    pub fn from_columns(t: &Table, hint: &ColumnMap) -> R<Self> {
        let missing = "Нужны точные имена доступных столбцов из одной таблицы.";
        let repeated = "Для разных полей нужны разные столбцы.";
        let locate = |s: &String| t.columns.iter().position(|name| name == s).ok_or(missing);
        let title = locate(&hint.title)?;
        let mut m = Self::detect(t, Some(title))?;
        // Never disable a known deletion flag, timestamp or status.
        let mut used = std::collections::HashSet::from([title]);
        for (input, dest) in [
            (&hint.id, &mut m.id),
            (&hint.body, &mut m.body),
            (&hint.parent, &mut m.parent),
            (&hint.done, &mut m.done),
            (&hint.deadline, &mut m.due),
            (&hint.start, &mut m.start),
            (&hint.end, &mut m.end),
            (&hint.minutes, &mut m.minutes),
            (&hint.project, &mut m.project_name),
            (&hint.tags, &mut m.tags),
        ] {
            if let Some(name) = input {
                let i = locate(name)?;
                if !used.insert(i) {
                    return Err(repeated);
                }
                *dest = Some(i);
            }
        }
        if let Some(name) = &hint.deleted {
            let i = locate(name)?;
            if !used.insert(i) || m.deleted.is_some_and(|v| v != i) {
                return Err("Поле удаления не совпадает с распознанным в источнике.");
            }
            m.deleted = Some(i);
        }
        if hint.parent.is_some() && m.id.is_none() {
            return Err("Для подзадач укажи поле id.");
        }
        if [
            m.id,
            m.parent,
            m.deleted,
            m.deleted_time,
            m.status,
            m.done,
            m.done_time,
            m.body,
            m.due,
            m.start,
            m.end,
            m.minutes,
            m.project,
            m.project_name,
            m.tags,
        ]
        .contains(&Some(title))
        {
            return Err(repeated);
        }
        Ok(m)
    }
}
type Directory = HashMap<String, String>;
#[derive(Default)]
pub(super) struct Relations {
    pub projects: Directory,
    pub tags: HashMap<String, Vec<String>>,
    pub missing_tags: usize,
    pub linked: bool,
}
fn directory(t: &Table, ids: &[&str], stop: &AtomicBool, used: &mut usize) -> R<Directory> {
    let (Some(idx), Some(name)) = (
        col(t, ids),
        col(
            t,
            &[
                "title",
                "name",
                "projectname",
                "projecttitle",
                "tagname",
                "tagtitle",
                "label",
                "zname",
                "ztitle",
                "text",
                "название",
            ],
        ),
    ) else {
        return Ok(Directory::new());
    };
    let del = col(t, DELETED);
    let del_time = col(t, DELETED_AT);
    let mut out = Directory::new();
    t.scan_for_agent(stop, |_, row| {
        if deleted(field(row, del)) || deleted(field(row, del_time)) {
            return Ok(());
        }
        if let (Some(key), Some(name)) = (id(&row[idx]), text(&row[name])) {
            if name.len() > 1024 {
                return Ok(());
            }
            *used += name.len() + key.len();
            if *used > 4 * 1024 * 1024 || out.len() >= 50000 {
                return Err("Слишком большой справочник проектов или тегов. Импорт остановлен.");
            }
            out.entry(key)
                .and_modify(|v| v.clear())
                .or_insert_with(|| name.into());
        }
        Ok(())
    })?;
    out.retain(|_, v| !v.is_empty());
    Ok(out)
}
impl Relations {
    pub fn read(tables: &[&Table], task: &Table, m: &Mapping, stop: &AtomicBool) -> R<Self> {
        let select = |names: &[&str]| {
            names.iter().find_map(|n| {
                tables
                    .iter()
                    .copied()
                    .find(|t| t.same_database(task) && key(&t.name) == *n)
            })
        };
        let mut out = Self::default();
        let mut used = 0;
        if let Some(i) = m.project {
            let names: &[&str] = match key(&task.columns[i]).as_str() {
                "listid" | "list" => &["lists", "list", "tasklists", "tasklist"],
                "folderid" => &["folders", "folder"],
                "categoryid" | "category" => &["categories", "category"],
                _ => &[
                    "projects",
                    "project",
                    "projectentity",
                    "projecttable",
                    "zproject",
                    "tblprojects",
                    "проекты",
                ],
            };
            if let Some(t) = select(names) {
                out.projects = directory(
                    t,
                    &[
                        "id",
                        "projectid",
                        "uuid",
                        "projectuuid",
                        "zpk",
                        "listid",
                        "categoryid",
                        "folderid",
                    ],
                    stop,
                    &mut used,
                )?;
            }
        }
        if m.id.is_none() {
            return Ok(out);
        }
        if let Some(t) = select(&[
            "tasktags",
            "tasktag",
            "tagtasks",
            "tagtask",
            "tasktagcrossref",
            "tasktagrelation",
            "tasktotag",
            "tagtotask",
            "tasklabels",
            "tasklabel",
            "tasktagmap",
            "taskstag",
            "taskstags",
            "tasktagsjoin",
            "tasktaglinks",
        ]) {
            let (Some(task_id), Some(tag_id)) = (
                col(t, &["taskid", "taskuuid", "task", "todoid"]),
                col(t, &["tagid", "taguuid", "tag", "labelid"]),
            ) else {
                return Ok(out);
            };
            let tags = if let Some(t) = select(&[
                "tags",
                "tag",
                "tagentity",
                "tagtable",
                "labels",
                "label",
                "теги",
            ]) {
                directory(
                    t,
                    &["id", "tagid", "uuid", "taguuid", "labelid"],
                    stop,
                    &mut used,
                )?
            } else {
                Directory::new()
            };
            let del = col(t, DELETED);
            let del_time = col(t, DELETED_AT);
            t.scan_for_agent(stop, |_, row| {
                if deleted(field(row, del)) || deleted(field(row, del_time)) {
                    return Ok(());
                }
                let Some(task) = id(&row[task_id]) else {
                    return Ok(());
                };
                let value = id(&row[tag_id]);
                let Some(tag) = value.as_ref().and_then(|n| tags.get(n)) else {
                    out.missing_tags += 1;
                    return Ok(());
                };
                let v = out.tags.entry(task.clone()).or_default();
                if v.iter().any(|t| t == tag) {
                    return Ok(());
                }
                if v.len() < 12 && !tag.contains(',') {
                    used += tag.len() + task.len();
                    if used > 8 * 1024 * 1024 {
                        return Err("Слишком много связей с тегами. Импорт остановлен.");
                    }
                    v.push(tag.clone());
                } else {
                    out.missing_tags += 1;
                }
                Ok(())
            })?;
            out.linked = true;
        }
        Ok(out)
    }
}
