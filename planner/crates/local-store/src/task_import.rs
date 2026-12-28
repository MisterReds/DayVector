//! Deterministic local transfer of tasks from a read-only document. The same
//! preview and atomic commit serve Settings and Chat. No SQL leaves the app.
#[path = "task_import_fields.rs"]
mod fields;
#[path = "task_import_history.rs"]
mod history;
use super::{sqlite_preview::Table, Labels, PlanningEdit, Store};
pub use fields::ColumnMap;
use fields::*;
pub use history::{Receipt, RECEIPTS_PER_PAGE};
use planner_domain::{CardDraft, TimeSpan, Title};
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::atomic::AtomicBool,
};
type R<T> = Result<T, &'static str>;
type Hash = [u8; 32];
const ERR: &str = "Не удалось записать задачи. Импорт отменён.";
struct Row {
    title: Title,
    body: String,
    done: bool,
    deadline: Option<i64>,
    block: Option<TimeSpan>,
    labels: Labels,
    source_id: Option<String>,
    parent_key: Option<String>,
    parent: Option<usize>,
}
type Matches = Vec<Option<(String, bool)>>;
pub struct Batch {
    rows: Vec<Row>,
    order: Vec<usize>,
    source: String,
    fingerprint: Hash,
    skipped: usize,
    expected: Option<Matches>,
    previous: Option<Receipt>,
    pub preview: String,
}
fn key(s: &str) -> String {
    s.to_lowercase().replace(['_', ' ', '-'], "")
}
fn col(t: &Table, names: &[&str]) -> Option<usize> {
    names
        .iter()
        .find_map(|n| t.columns.iter().position(|s| key(s) == *n))
}
#[derive(Default)]
struct Stats {
    deleted: usize,
    invalid: usize,
    unknown: usize,
    broken_dates: usize,
    unresolved: usize,
    dropped_tags: usize,
    dropped_projects: usize,
}
fn labels(
    cells: &[Value],
    m: &Mapping,
    map: &Relations,
    source_id: &Option<String>,
    s: &mut Stats,
) -> Labels {
    let project = field(cells, m.project);
    let mut name = text(field(cells, m.project_name))
        .or_else(|| {
            id(project)
                .as_ref()
                .and_then(|p| map.projects.get(p))
                .map(String::as_str)
        })
        .or_else(|| {
            if m.literal_project {
                text(project)
                    .filter(|n| n.parse::<i64>().is_err() && uuid::Uuid::parse_str(n).is_err())
            } else {
                None
            }
        });
    if name.is_some_and(|n| Labels::parse(n, "").is_err()) {
        name = None;
    }
    if name.is_none() && (!missing(project) || !missing(field(cells, m.project_name))) {
        s.dropped_projects += 1;
    }
    let mut tags = Vec::new();
    let t = field(cells, m.tags);
    if let Some(input) = text(t) {
        if input.len() > 4096 {
            s.dropped_tags += 1;
        } else if input.starts_with('[') {
            match serde_json::from_str::<Vec<String>>(input) {
                Ok(values) => tags = values,
                Err(_) => s.dropped_tags += 1,
            }
        } else {
            tags.extend(input.split([',', ';']).map(str::to_owned));
        }
    } else if !missing(t) {
        s.dropped_tags += 1;
    }
    if let Some(linked) = source_id.as_ref().and_then(|v| map.tags.get(v)) {
        tags.extend(linked.iter().cloned());
    }
    let mut valid = Vec::new();
    let mut seen = HashSet::new();
    for t in &tags {
        let t = t.trim().trim_start_matches('#').trim();
        if t.is_empty() || !seen.insert(t.to_lowercase()) {
            continue;
        }
        if t.contains(',') || Labels::parse("", t).is_err() || valid.len() >= 12 {
            s.dropped_tags += 1;
        } else {
            valid.push(t);
        }
    }
    Labels::parse(name.unwrap_or(""), &valid.join(",")).unwrap_or_default()
}
fn row(
    cells: &[Value],
    m: &Mapping,
    map: &Relations,
    local: LocalTime,
    s: &mut Stats,
) -> Option<Row> {
    let status = field(cells, m.status);
    if deleted(field(cells, m.deleted))
        || deleted(field(cells, m.deleted_time))
        || text(status).is_some_and(|v| {
            matches!(
                key(v).as_str(),
                "deleted" | "trashed" | "removed" | "удалено"
            )
        })
    {
        s.deleted += 1;
        return None;
    }
    let title = Title::parse(&cells[m.title].as_str()?.replace(['\r', '\n'], " ")).ok()?;
    if title.as_str().len() > 4096 {
        return None;
    }
    let body = match field(cells, m.body) {
        Value::Null => String::new(),
        Value::String(s) if !s.contains('\0') => s.clone(),
        _ => return None,
    };
    let done = if m.done.is_some() {
        flag(field(cells, m.done))
    } else if m.done_time.is_some() {
        let v = field(cells, m.done_time);
        flag(v).or_else(|| date(v, local, true).map(|_| true))
    } else {
        flag(status)
    }
    .unwrap_or_else(|| {
        s.unknown += 1;
        false
    });
    let due = field(cells, m.due);
    let deadline = date(due, local, true);
    if deadline.is_none() && !missing(due) {
        s.broken_dates += 1;
    }
    let start = field(cells, m.start);
    let end = field(cells, m.end);
    let duration = field(cells, m.minutes);
    let block = date(start, local, false).and_then(|a| {
        let b = date(end, local, false).or_else(|| {
            let n = duration.as_i64().or_else(|| text(duration)?.parse().ok())?;
            if !missing(end) || !(1..=1440).contains(&n) {
                return None;
            }
            a.checked_add(n * 60)
        })?;
        if b - a > 86400 {
            return None;
        }
        TimeSpan::new(a, b).ok()
    });
    if block.is_none() && (!missing(start) || !missing(end)) {
        s.broken_dates += 1;
    }
    let source_id = id(field(cells, m.id));
    let parent_key = id(field(cells, m.parent)).filter(|k| k != "0" && k != "-1");
    let labels = labels(cells, m, map, &source_id, s);
    Some(Row {
        title,
        body,
        done,
        deadline,
        block,
        labels,
        source_id,
        parent_key,
        parent: None,
    })
}
fn hierarchy(rows: &mut [Row], stats: &mut Stats) -> Vec<usize> {
    let mut ids = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        if let Some(id) = &r.source_id {
            ids.entry(id.clone())
                .and_modify(|k| *k = None)
                .or_insert(Some(i));
        }
    }
    let mut children = vec![Vec::new(); rows.len()];
    let mut queue = VecDeque::new();
    for (i, r) in rows.iter_mut().enumerate() {
        if let Some(k) = &r.parent_key {
            r.parent = ids.get(k).copied().flatten().filter(|p| *p != i);
            if r.parent.is_none() {
                stats.unresolved += 1;
            }
        }
        if let Some(p) = r.parent {
            children[p].push(i);
        } else {
            queue.push_back((i, 0));
        }
    }
    let mut order = Vec::with_capacity(rows.len());
    let mut seen = vec![false; rows.len()];
    while let Some((i, depth)) = queue.pop_front() {
        seen[i] = true;
        order.push(i);
        for &child in &children[i] {
            if depth >= 128 {
                rows[child].parent = None;
                stats.unresolved += 1;
                queue.push_back((child, 0));
            } else {
                queue.push_back((child, depth + 1));
            }
        }
    }
    // Keep the content even for corrupt cycles, never attach it arbitrarily.
    for (i, r) in rows.iter_mut().enumerate() {
        if !seen[i] {
            r.parent = None;
            stats.unresolved += 1;
            order.push(i);
        }
    }
    order
}
impl Batch {
    /// Explicit TXT selection. Preview as new Inbox items, including in a
    /// non-empty store. The file's line order and multiplicity are significant.
    pub fn from_list(lines: &super::PortableImport) -> R<Self> {
        let mut hash = Context::new(&SHA256);
        hash.update(b"dayvector-text-lines-v1\0");
        let mut rows = Vec::new();
        for text in lines.titles() {
            hash.update(&(text.len() as u64).to_le_bytes());
            hash.update(text.as_bytes());
            rows.push(Row {
                title: Title::parse(text).map_err(|_| "Проверь длину строк в списке.")?,
                body: String::new(),
                done: false,
                deadline: None,
                block: None,
                labels: Labels::default(),
                source_id: None,
                parent_key: None,
                parent: None,
            });
        }
        if rows.is_empty() {
            return Err("Список пуст.");
        }
        let skipped = lines.counts().skipped_blank_lines;
        let mut preview = format!(
            "Список TXT · задач {}\nПустых строк {skipped}\n\n",
            rows.len()
        );
        for row in rows.iter().take(5) {
            let title: String = row
                .title
                .as_str()
                .chars()
                .take(80)
                .map(|c| {
                    if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                    {
                        '�'
                    } else {
                        c
                    }
                })
                .collect();
            preview.push_str(&format!("• {title}\n"));
        }
        preview.push_str("\nНовые задачи попадут во «Входящие». Даты останутся текстом. Совпадения по названию и описанию пропустим. При подключении к домашнему серверу изменения попадут в очередь.");
        Ok(Self {
            source: "Список TXT".into(),
            order: (0..rows.len()).collect(),
            rows,
            fingerprint: hash.finish().as_ref().try_into().map_err(|_| ERR)?,
            skipped,
            expected: None,
            previous: None,
            preview,
        })
    }
    pub fn prepare(tables: &[&Table], stop: &AtomicBool) -> R<Self> {
        Self::prepare_local(tables, stop, fields::utc)
    }
    pub fn prepare_local(tables: &[&Table], stop: &AtomicBool, local: LocalTime) -> R<Self> {
        let t = choose(tables)?;
        let m = Mapping::new(t)?;
        Self::scan(tables, t, m, stop, local)
    }

    pub fn prepare_mapped(
        tables: &[&Table],
        hint: &ColumnMap,
        stop: &AtomicBool,
        local: LocalTime,
    ) -> R<Self> {
        let t = hint
            .table
            .checked_sub(1)
            .and_then(|i| tables.get(i))
            .ok_or("Нет такой таблицы в выбранном файле.")?;
        let m = Mapping::from_columns(t, hint)?;
        let mut b = Self::scan(tables, t, m, stop, local)?;
        b.preview = format!(
            "Поля выбрал агент. Проверь примеры и названия столбцов ниже.\n\n{}",
            b.preview
        );
        Ok(b)
    }
    fn scan(
        tables: &[&Table],
        t: &Table,
        m: Mapping,
        stop: &AtomicBool,
        local: LocalTime,
    ) -> R<Self> {
        let links = Relations::read(tables, t, &m, stop)?;
        let mut stats = Stats {
            dropped_tags: links.missing_tags,
            ..Default::default()
        };
        let mut rows = Vec::new();
        let mut bytes = 0;
        let total = t.scan_for_agent(stop, |_, cells| {
            let deleted = stats.deleted;
            if let Some(r) = row(cells, &m, &links, local, &mut stats) {
                bytes += r.title.as_str().len()
                    + r.body.len()
                    + r.labels.project.len()
                    + r.labels.tags.iter().map(String::len).sum::<usize>();
                if rows.len() >= 25000 || bytes > 24 * 1024 * 1024 {
                    return Err(
                        "Больше 25 000 задач или 24 МБ текста. Раздели базу. Ничего не добавлено.",
                    );
                }
                rows.push(r);
            } else if deleted == stats.deleted {
                stats.invalid += 1;
            }
            Ok(())
        })?;
        if rows.is_empty() {
            return Err(
                "Нет подходящих задач. Проверь удалённые записи, названия и описания в «Обзоре».",
            );
        }
        let order = hierarchy(&mut rows, &mut stats);
        let mut hash = Context::new(&SHA256);
        for r in &rows {
            let data = serde_json::to_vec(&(
                r.title.as_str(),
                &r.body,
                r.done,
                r.deadline,
                r.block.map(|v| (v.start_utc(), v.end_utc())),
                &r.labels.project,
                &r.labels.tags,
                &r.source_id,
                r.parent,
            ))
            .map_err(|_| ERR)?;
            hash.update(&(data.len() as u64).to_le_bytes());
            hash.update(&data);
        }
        let fingerprint = hash.finish().as_ref().try_into().map_err(|_| ERR)?;
        let label = |c: Option<usize>| c.map_or("нет", |i| t.columns[i].as_str());
        let closed = rows.iter().filter(|r| r.done).count();
        let children = rows.iter().filter(|r| r.parent.is_some()).count();
        let due = rows.iter().filter(|r| r.deadline.is_some()).count();
        let blocks = rows.iter().filter(|r| r.block.is_some()).count();
        let projects = rows.iter().filter(|r| !r.labels.project.is_empty()).count();
        let tags = rows.iter().filter(|r| !r.labels.tags.is_empty()).count();
        let skipped = stats.deleted + stats.invalid;
        let mut preview=format!("{} · строк {total}\nОткрытых {} · завершённых {closed}\nПропущено {skipped} · в том числе удалённых {}\n\nПодзадачи {children} · сроки {due}\nБлоки времени {blocks}\nС проектом {projects} · с тегами {tags}\n",t.name,rows.len()-closed,stats.deleted);
        preview.push_str("\nПереносим задачи. История событий, напоминания, файлы и настройки останутся в источнике. Существующие задачи не меняются.\n");
        let done = m.done.or(m.done_time).or(m.status);
        if done.is_none() {
            preview.push_str("\nСтатус не найден. Задачи будут открытыми.\n");
        }
        for (n, why) in [
            (stats.unknown, "Неизвестный статус, оставим открытыми"),
            (
                stats.unresolved,
                "Не удалось связать с родителем, сохраним отдельно",
            ),
            (stats.dropped_tags, "Пропущено тегов или связей"),
            (stats.dropped_projects, "Не распознано проектов"),
            (stats.broken_dates, "Не распознано сроков или интервалов"),
        ] {
            if n > 0 {
                preview.push_str(&format!("\n{why} — {n}"));
            }
        }
        preview.push_str("\nПримеры\n");
        for r in rows.iter().take(3) {
            preview.push_str(&format!(
                "• {}\n",
                r.title.as_str().chars().take(64).collect::<String>()
            ));
        }
        preview.push_str(&format!(
            "\nНазвание — {}\nОписание — {}\nВыполнение — {}\nУдаление — {}",
            t.columns[m.title],
            label(m.body),
            label(done),
            label(m.deleted.or(m.deleted_time))
        ));
        for (caption, i) in [
            ("Идентификатор", m.id),
            ("Срок", m.due),
            ("Начало", m.start),
            ("Конец", m.end),
            ("Минуты", m.minutes),
            ("Родитель", m.parent),
            ("Проект", m.project_name.or(m.project)),
            ("Теги", m.tags),
        ] {
            if i.is_some() {
                preview.push_str(&format!("\n{caption} — {}", label(i)));
            }
        }
        if links.linked {
            preview.push_str("\nТеги из таблицы связей");
        }
        if due > 0 {
            preview.push_str("\nСрок без времени — 23:59 на телефоне.");
        }
        preview.push_str("\n\nСовпадения по названию и описанию пропустим. Если подключён домашний сервер, новые задачи попадут в очередь.");
        Ok(Self {
            source: t.name.clone(),
            rows,
            order,
            skipped,
            expected: None,
            previous: None,
            fingerprint,
            preview,
        })
    }
    fn match_ids(&self, tx: &rusqlite::Connection, visible_only: bool) -> R<Matches> {
        let mut existing = HashMap::new();
        let hidden = {
            let mut q = tx.prepare("SELECT id FROM hidden_tasks").map_err(|_| ERR)?;
            let records = q
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|_| ERR)?;
            records
                .collect::<rusqlite::Result<HashSet<_>>>()
                .map_err(|_| ERR)?
        };
        for t in super::read_tasks(tx).map_err(|_| ERR)? {
            if visible_only && hidden.contains(&t.id) {
                continue;
            }
            existing
                .entry((t.title, t.body_md))
                .or_insert_with(VecDeque::new)
                .push_back(t.id);
        }

        let mut matched = vec![None; self.rows.len()];
        for &i in &self.order {
            let r = &self.rows[i];
            if let Some(old) = existing
                .get_mut(&(r.title.as_str().to_owned(), r.body.clone()))
                .and_then(|q| q.pop_front())
            {
                let is_hidden = hidden.contains(&old);
                matched[i] = Some((old, is_hidden));
            }
        }
        Ok(matched)
    }
    /// Opt-in agent comparison. Keep private IDs, task bodies and all
    /// information about the trash local. Existing duplicate rows match 1:1.
    pub fn compare_visible(&self, store: &Store) -> R<Value> {
        let tx = store.0.unchecked_transaction().map_err(|_| ERR)?;
        let matches = self.match_ids(&tx, true)?.iter().flatten().count();
        Ok(
            serde_json::json!({"visible_matches":matches,"no_visible_match":self.len()-matches,"rule":"Exact title and description, one visible task per source row. Not a prediction of newly inserted tasks."}),
        )
    }
    /// Attach the exact local matches to the review. Reject a changed decision
    /// at commit time, including a parent moved to trash during the preview.
    pub fn compare(mut self, store: &Store) -> R<Self> {
        let tx = store.0.unchecked_transaction().map_err(|_| ERR)?;
        self.previous = history::matching(&tx, &self.fingerprint).map_err(|_| ERR)?;
        if let Some(r) = &self.previous {
            let state = if r.in_trash {
                "Задачи из этого переноса в корзине"
            } else {
                "Эти задачи уже добавлены"
            };
            self.preview = format!("{state} · {}.\n\n{}", r.added, self.preview);
            return Ok(self);
        }
        let ids = self.match_ids(&tx, false)?;
        let existing = ids.iter().flatten().count();
        let add = self.rows.len() - existing;
        let hidden = ids.iter().flatten().filter(|(_, v)| *v).count();
        let note = if hidden > 0 {
            format!(" · в корзине {hidden}")
        } else {
            String::new()
        };
        self.preview = format!(
            "Добавим {add} · совпадений {existing}{note}\n\n{}",
            self.preview
        );
        self.expected = Some(ids);
        Ok(self)
    }
    /// Only the group detected during preview. The live receipt is re-read
    /// before a group action, including after another local edit.
    pub fn previous_import(&self) -> Option<&Receipt> {
        self.previous.as_ref()
    }
    pub fn to_add(&self) -> usize {
        if self.previous.is_some() {
            return 0;
        }
        self.expected.as_ref().map_or(self.rows.len(), |m| {
            m.iter().filter(|x| x.is_none()).count()
        })
    }
    /// Counts only, without names, row contents or planner IDs. Source counts
    /// stay distinct from matches in the user's private planner.
    pub fn totals(&self) -> Value {
        serde_json::json!({
            "tasks": self.rows.len(), "skipped":self.skipped,
            "done":self.rows.iter().filter(|r|r.done).count(),
            "children":self.rows.iter().filter(|r|r.parent.is_some()).count(),
            "deadlines":self.rows.iter().filter(|r|r.deadline.is_some()).count(),
            "time_blocks":self.rows.iter().filter(|r|r.block.is_some()).count(),
            "with_project":self.rows.iter().filter(|r|!r.labels.project.is_empty()).count(),
            "with_tags":self.rows.iter().filter(|r|!r.labels.tags.is_empty()).count()
        })
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn apply(&self, store: &mut Store) -> R<(usize, usize)> {
        let tx = store
            .0
            .transaction_with_behavior(super::TransactionBehavior::Immediate)
            .map_err(|_| ERR)?;
        if history::matching(&tx, &self.fingerprint)
            .map_err(|_| ERR)?
            .is_some()
        {
            return Ok((0, self.rows.len()));
        }
        if self.previous.is_some() {
            return Err("Прошлый перенос изменился. Проверь файл заново.");
        }
        let matched = self.match_ids(&tx, false)?;
        if self
            .expected
            .as_ref()
            .is_some_and(|before| before != &matched)
        {
            return Err("Список совпадений изменился. Открой перенос заново.");
        }
        let mut created = vec![false; self.rows.len()];
        let mut ids = vec![None; self.rows.len()];
        let mut new = Vec::new();
        let server = super::sync::is_enabled(&tx).map_err(|_| ERR)?;
        for &i in &self.order {
            let r = &self.rows[i];
            if let Some((old, hidden)) = &matched[i] {
                if !hidden {
                    ids[i] = Some(old.clone());
                }
                continue;
            }
            let parent_id = r.parent.and_then(|p| ids[p].clone());
            let draft = CardDraft {
                id: None,
                title: Title::parse(r.title.as_str())?,
                body_md: r.body.clone(),
                done: r.done,
                parent_id,
                deadline_utc: r.deadline,
                block: r.block,
                checklist: vec![],
            };
            let id = if server {
                let edit = PlanningEdit {
                    expected: &[],
                    additional: vec![],
                    labels: r.labels.clone(),
                };
                Store::write_card(&tx, draft, None, None, Some(edit))
                    .map_err(|_| ERR)?
                    .task
                    .id
            } else {
                insert_local(&tx, draft, &r.labels).map_err(|_| ERR)?
            };
            let root = !r.parent.is_some_and(|p| created[p]);
            created[i] = true;
            new.push((id.clone(), root));
            ids[i] = Some(id);
        }
        let added = new.len();
        let existing = self.rows.len() - added;
        if added > 0 {
            let receipt = Receipt {
                id: 0,
                created: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| ERR)?
                    .as_secs() as i64,
                source: self.source.clone(),
                added,
                existing,
                skipped: self.skipped,
                in_trash: false,
            };
            history::record(&tx, &receipt, &self.fingerprint, &new).map_err(|_| ERR)?;
        }
        tx.commit().map_err(|_| ERR)?;
        Ok((added, existing))
    }
}
// Only for new UUIDs and the topologically validated tree, with sync off.
// Reused statements avoid reading back every task twice on large transfers.
fn insert_local(
    tx: &rusqlite::Connection,
    d: CardDraft,
    labels: &Labels,
) -> super::StoreResult<String> {
    use rusqlite::params;
    let id = uuid::Uuid::new_v4().to_string();
    tx.prepare_cached(
        "INSERT INTO tasks(id,title,body_md,done,deadline_utc,parent_id) VALUES(?,?,?,?,?,?)",
    )?
    .execute(params![
        id,
        d.title.as_str(),
        d.body_md,
        d.done,
        d.deadline_utc,
        d.parent_id
    ])?;
    if d.parent_id.is_some() {
        tx.prepare_cached("INSERT INTO local_subtask_before_sync(task_id) VALUES(?)")?
            .execute([&id])?;
    }
    if let Some(span) = d.block {
        tx.prepare_cached("INSERT INTO time_blocks(id,task_id,start_utc,end_utc) VALUES(?,?,?,?)")?
            .execute(params![
                uuid::Uuid::new_v4().to_string(),
                id,
                span.start_utc(),
                span.end_utc()
            ])?;
    }
    if !labels.project.is_empty() || !labels.tags.is_empty() {
        labels.write(tx, &id)?;
    }
    Ok(id)
}

/// An offline shortcut for explicit, single-purpose transfers. Everything
/// ambiguous or multi-step remains available to the agent's tool loop.
pub fn is_transfer(text: &str) -> bool {
    let s = text
        .to_lowercase()
        .replace('ё', "е")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let has = |parts: &[&str]| parts.iter().any(|v| s.contains(v));
    let mut words = s.split(|c: char| !c.is_alphanumeric());
    if words.clone().any(|w| {
        matches!(
            w,
            "не" | "задачу" | "задачку" | "одну" | "некоторые" | "частично" | "если"
        )
    }) {
        return false;
    }
    let explicit = words.any(|word| {
        matches!(
            word,
            "перенеси"
                | "перенесите"
                | "перенести"
                | "импортируй"
                | "импортируйте"
                | "импортировать"
                | "перетащи"
                | "скопируй"
                | "загрузи"
                | "добавь"
        )
    });
    let file = has(&[
        "баз",
        "из бд",
        "из архива",
        "файла",
        "json",
        "sqlite",
        "выгрузк",
        "бэкап",
        "бекап",
        "резервной копии",
        "импортируй бд",
    ]);
    if !(explicit || s.starts_with("импорт "))
        || !(has(&["задач", "дела"]) || file && has(&["все", "импортир", "всю базу", "целиком"]))
    {
        return false;
    }
    if has(&[
        "спланир",
        "запланир",
        "распредели",
        "подбери",
        "найди ",
        "сверь",
        "сравни",
        "разбери",
        "потом ",
        "следом ",
        "сначала ",
        "по времени",
        "выдели",
        "завершенн",
        "напомни",
        "и распланир",
        "и создай",
        "и составь",
        " и затем",
        "а потом",
        "далее",
        "затем",
        "проверь",
        "проанализир",
        "расскажи",
        "покажи",
        "сколько",
        "объясни",
        "почему",
        "можно ли",
        "что будет",
        "получилось",
        "не удалось",
        "не получилось",
        "ошибк",
        "помоги",
        "нельзя",
        "незаверш",
        "невыполн",
        "открыты",
        "просрочен",
        "выполнен",
        "сегодняшн",
        "важны",
        "приоритет",
        "по тег",
        "с тег",
        "за месяц",
        "не перен",
        "не импорт",
        "как ",
        "?",
        "только ",
        "не скопир",
        "не добав",
        "не загру",
        "не надо",
        "не нужно",
        "не хочу",
        "не стоит",
        "не меняй",
        "не трогай",
        "часть ",
        "кроме ",
        "на завтра",
        "на сегодня",
        "на послезавтра",
        "на следующ",
        "в календар",
        "проект ",
        "в понедельник",
        "на понедельник",
    ]) {
        return false;
    }
    has(&[
        "импорт",
        "сюда",
        "из базы",
        "из этой базы",
        "из моей базы",
        "из резервной копии",
        "из выгрузки",
        "всю базу",
        "из бд",
        "из файла",
        "из этого файла",
        "из архива",
        "из таблиц",
        "в приложение",
        "в dayvector",
        "в дейвектор",
        "из sqlite",
        "из json",
        "в планировщик",
        "в этот планировщик",
    ])
}
#[cfg(test)]
mod tests {
    use super::*;
    fn batch(rows: Vec<Value>) -> Batch {
        let n = rows.len();
        let data = format!(
            r#"{{"format":"dayvector-tables-1","wal_not_included":false,"tables":[{{"id":1,"name":"Tasks","columns":["title","description","isCompleted","isDeleted"],"rows":{},"count":{n}}}],"total_rows":{n}}}"#,
            serde_json::to_string(&rows).unwrap()
        );
        let snap =
            crate::sqlite_preview::read_export(data.as_bytes(), data.len(), &std::env::temp_dir())
                .unwrap();
        Batch::prepare(&[&snap.tables[0]], &AtomicBool::new(false)).unwrap()
    }
    #[test]
    fn bulk_reopen_and_retry() {
        let b = batch(
            (1..=5201)
                .map(|n| serde_json::json!([format!("Задача {n}"), "текст", n % 2, 0]))
                .collect(),
        );
        let p = std::env::temp_dir().join(super::super::Uuid::new_v4().to_string());
        let mut store = Store::open(&p).unwrap();
        assert_eq!(b.apply(&mut store).unwrap(), (5201, 0));
        drop(store);
        let mut store = Store::open(&p).unwrap();
        assert_eq!(b.apply(&mut store).unwrap(), (0, 5201));
        let t = store.tasks().unwrap();
        assert_eq!(t.len(), 5201);
        assert_eq!(t[5200].title, "Задача 5201");
        assert!(t[5200].done);
        assert_eq!(t[1].body_md, "текст");
        drop(store);
        std::fs::remove_file(p).unwrap();
    }
    #[test]
    fn failure_rolls_back_and_duplicates_are_preserved() {
        let b = batch(
            serde_json::json!([
                ["one", "", 0, 0],
                ["one", "", 0, 0],
                ["bad", "", 1, 0],
                ["deleted", "", 0, 1],
                ["", "", 0, 0]
            ])
            .as_array()
            .unwrap()
            .clone(),
        );
        let mut s = Store::open(Path::new(":memory:")).unwrap();
        s.0.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON tasks WHEN new.title='bad' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        assert!(b.apply(&mut s).is_err());
        assert!(s.tasks().unwrap().is_empty());
        s.0.execute_batch("DROP TRIGGER fail").unwrap();
        assert_eq!(b.apply(&mut s).unwrap(), (3, 0));
        assert_eq!(b.apply(&mut s).unwrap(), (0, 3));
    }
    use std::path::Path;
    #[test]
    fn transfer_prompt() {
        assert!(is_transfer("Все задачи перенести сюда."));
        assert!(!is_transfer("Как перенести задачи?"));
        assert!(!is_transfer("Не переноси задачи"));
        for prompt in [
            "Перенеси из базы все задачи и спланируй мой день",
            "Перенеси задачи из этой базы, затем найди среди них незавершённые",
            "Сверь мои дела и перенеси задачи из базы",
            "Перенеси задачи из базы и напомни о встрече",
            "Покажи, как импортировать базу",
            "Перенеси только завершенные задачи сюда",
        ] {
            assert!(!is_transfer(prompt), "{prompt}");
        }
    }
}
