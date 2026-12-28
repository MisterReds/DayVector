//! The planner is projected only after permission. Public references are local
//! to this request. UUIDs and all unrequested card contents stay on the device.
use super::{parse_time, INVALID, R};
use crate::{
    conversation::{Draft, Item},
    time,
};
use planner_domain::{PlanTarget, TimeSpan};
use planner_local_store::{EntryFilter, Store};
use serde::Deserialize;
use serde_json::{json, Value};

const READ_ERROR: &str = "Не удалось прочитать планировщик.";
const RANGE: &str = "Укажи местные from и until в формате YYYY-MM-DD HH:MM, интервал до 31 дня.";
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum View {
    Open,
    Done,
    Unscheduled,
    Overdue,
    Deadlines,
    Agenda,
    Notes,
    Details,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    view: View,
    #[serde(default)]
    query: String,
    from: Option<String>,
    until: Option<String>,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
    #[serde(default)]
    from_import: bool,
    #[serde(default)]
    include_text: bool,
    target: Option<usize>,
}

fn interval(r: &Request) -> R<Option<TimeSpan>> {
    match (&r.from, &r.until, &r.view) {
        (Some(begin), Some(end), View::Agenda | View::Deadlines) => {
            let start = parse_time(begin).ok_or(RANGE)?;
            let end = parse_time(end).ok_or(RANGE)?;
            if end - start > 31 * 86400 + 3600 {
                return Err(RANGE);
            }
            TimeSpan::new(start, end).map(Some).map_err(|_| RANGE)
        }
        (_, _, View::Agenda | View::Deadlines) => Err(RANGE),
        (None, None, _) => Ok(None),
        _ => Err("Даты применимы к agenda или deadlines."),
    }
}
fn stamp(at: i64) -> R<String> {
    time::format(at).map_err(|_| RANGE)
}
fn key(s: &str) -> String {
    s.trim().to_lowercase().replace('ё', "е")
}
fn number(target: PlanTarget, draft: &mut Draft) -> R<usize> {
    if let Some((i, old)) = draft
        .targets()
        .enumerate()
        .find(|(_, t)| t.task_id == target.task_id && t.block_id == target.block_id)
    {
        if old != &target {
            return Err("Задача изменилась во время чтения. Запроси новый план.");
        }
        return Ok(i + 1);
    }
    let next = draft.targets().count() + 1;
    if next > 500 {
        return Err("Слишком много целей. Сузь выборку.");
    }
    draft.items.push(Item {
        key: String::new(),
        title: String::new(),
        text: String::new(),
        targets: vec![target],
    });
    Ok(next)
}

/// Compute the complement of the union over the whole interval. A page of
/// matching labels must never make an occupied time slot appear free.
fn gaps(window: TimeSpan, mut occupied: Vec<TimeSpan>) -> R<Value> {
    occupied.sort_unstable_by_key(|s| s.start_utc());
    let mut cursor = window.start_utc();
    let mut result = Vec::new();
    let mut count = 0;
    let mut add = |a: i64, b: i64| -> R<()> {
        if a < b {
            count += 1;
            if result.len() < 32 {
                result.push(json!({"start":stamp(a)?,"end":stamp(b)?,"minutes":(b-a)/60}));
            }
        }
        Ok(())
    };
    for block in occupied {
        add(cursor, block.start_utc())?;
        cursor = cursor.max(block.end_utc());
    }
    add(cursor, window.end_utc())?;
    Ok(json!({"total":count,"windows":result,"more":count>32}))
}

/// Descriptions are opt-in per card. A visible title, not a UUID, is shown
/// to the model in the first step. Related entities are returned without IDs.
fn details(db: &Store, draft: &Draft, r: &Request) -> R<Value> {
    if r.from_import || !r.query.is_empty() || r.include_text || r.offset != 0 || r.limit.is_some()
    {
        return Err(INVALID);
    }
    let idx = r.target.and_then(|n| n.checked_sub(1)).ok_or(INVALID)?;
    let target = draft
        .targets()
        .nth(idx)
        .ok_or("Сначала найди задачу в этом запросе.")?;
    let card = db
        .agent_card(target)
        .map_err(|_| "Карточка изменилась или недоступна. Повтори поиск.")?;
    let text: String = card.description.chars().take(3200).collect();
    let checks = card
        .checklist
        .iter()
        .take(24)
        .map(|(title, done)| json!({"title":title,"done":done}))
        .collect::<Vec<_>>();
    let children = card
        .children
        .rows
        .iter()
        .map(|(_, title, done)| json!({"title":title,"done":done}))
        .collect::<Vec<_>>();
    Ok(json!({
        "target":idx+1,"title":target.title,"description":text,"clipped":text.len()!=card.description.len(),
        "project":card.labels.project,"tags":card.labels.tags,"parent":card.parent,
        "checklist":{"items":checks,"total":card.checklist.len(),"more":checks.len()<card.checklist.len()},
        "subtasks":{"items":children,"total":card.children.total,"done":card.children.done,"more":children.len()<card.children.total}
    }))
}

pub(super) fn read(
    db: &Store,
    draft: &mut Draft,
    args: Value,
    now: i64,
    receipt: Option<(i64, i64)>,
) -> R<Value> {
    let r: Request = serde_json::from_value(args).map_err(|_| INVALID)?;
    let n = r.limit.unwrap_or(12);
    if !(1..=32).contains(&n) || r.offset > 1_000_000 || r.query.len() > 240 {
        return Err(INVALID);
    }
    let range = interval(&r)?;
    if r.view == View::Details {
        return details(db, draft, &r);
    }
    if r.target.is_some()
        || (r.include_text && (r.view == View::Notes || r.query.trim().is_empty()))
    {
        return Err(INVALID);
    }
    if r.view == View::Notes {
        if r.from_import {
            return Err(INVALID);
        }
        let notes = db
            .entries(EntryFilter::Allowed, &r.query)
            .map_err(|_| READ_ERROR)?;
        let total = notes.len();
        let rows=notes.iter().filter(|e|e.allowed&&!e.archived).skip(r.offset).take(n.min(4))
            .map(|e|{
                let title:String=e.content.title.chars().take(200).collect();
                let text:String=e.content.body.chars().take(1600).collect();
                json!({"title":title,"text":text,"clipped":text.len()<e.content.body.len() || title.len()<e.content.title.len()})
            }).collect::<Vec<_>>();
        return Ok(json!({"total":total,"more":r.offset+rows.len()<total,"items":rows}));
    }
    let group = if r.from_import {
        let record = if let Some((id, created)) = receipt {
            db.import_receipt(id)
                .map_err(|_| READ_ERROR)?
                .filter(|r| r.created == created)
        } else {
            db.recent_imports()
                .map_err(|_| READ_ERROR)?
                .into_iter()
                .next()
        }
        .ok_or("Перенос не найден.")?;
        if record.in_trash {
            return Err("Последний перенос отменён. Задачи в корзине.");
        }
        let ids = db.imported_ids(record.id).map_err(|_| READ_ERROR)?;
        if ids.len() != record.added {
            return Err("Не удалось проверить состав переноса.");
        }
        Some(ids)
    } else {
        None
    };
    let mut tasks = db.agent_tasks().map_err(|_| READ_ERROR)?;
    let q = key(&r.query);
    let mut hits = None;
    if r.include_text {
        use planner_local_store::ListHit;
        // Search locally using the same folding as the task list. Identify
        // what matched. The full text is not sent with a search page.
        let rows = db.list_tasks(&r.query).map_err(|_| READ_ERROR)?;
        hits = Some(
            rows.into_iter()
                .filter_map(|t| {
                    let field = match t.hit? {
                        ListHit::Title => "title",
                        ListHit::Label => "project_or_tag",
                        ListHit::Note(_) => "description",
                        ListHit::Checklist { .. } => "checklist",
                    };
                    Some((t.id, field))
                })
                .collect::<std::collections::HashMap<_, _>>(),
        );
    }
    let mut occupied = Vec::new();
    let overlaps = |s: TimeSpan| {
        range.is_none_or(|w| s.start_utc() < w.end_utc() && s.end_utc() > w.start_utc())
    };
    let mut matches = Vec::new();
    for t in &mut tasks {
        if r.view == View::Agenda {
            occupied.extend(t.blocks.iter().map(|b| b.span).filter(|s| overlaps(*s)));
        }
        if group.as_ref().is_some_and(|g| !g.contains(&t.id)) {
            continue;
        }
        if hits.as_ref().map_or_else(
            || !q.is_empty() && !key(&t.title).contains(&q),
            |list| !list.contains_key(&t.id),
        ) {
            continue;
        }
        let accept = match r.view {
            View::Open => !t.done,
            View::Done => t.done,
            View::Unscheduled => !t.done && t.blocks.is_empty(),
            View::Overdue => !t.done && t.deadline.is_some_and(|d| d < now),
            View::Deadlines => {
                !t.done
                    && t.deadline.is_some_and(|d| {
                        range.is_some_and(|w| w.start_utc() <= d && d < w.end_utc())
                    })
            }
            View::Agenda => t.blocks.iter().any(|b| overlaps(b.span)),
            View::Notes | View::Details => false,
        };
        if accept {
            matches.push(t);
        }
    }
    if r.view == View::Agenda {
        matches.sort_by_key(|t| {
            t.blocks
                .iter()
                .filter(|b| overlaps(b.span))
                .map(|b| b.span.start_utc())
                .min()
        });
    } else if r.view != View::Done {
        matches.sort_by_key(|t| t.deadline.unwrap_or(i64::MAX));
    }
    let total = matches.len();
    let mut rows = Vec::new();
    // Resolve on a copy so rejected results cannot leave guessable references.
    let mut next = draft.clone();
    let mut bytes = 0;
    for t in matches.into_iter().skip(r.offset).take(n) {
        let mut current = next.clone();
        let title: String = t.title.chars().take(320).collect();
        let clipped = title != t.title;
        let mut row = json!({"title":title,"clipped":clipped,"done":t.done,"deadline":t.deadline.map(stamp).transpose()?});
        if let Some(field) = hits.as_ref().and_then(|list| list.get(&t.id)) {
            row["matched_in"] = json!(field);
        }
        let blocks: std::sync::Arc<[_]> = std::mem::take(&mut t.blocks).into();
        let mut resolve = |block_id| -> R<Option<usize>> {
            if t.done || clipped || blocks.len() > 64 {
                return Ok(None);
            }
            number(
                PlanTarget {
                    task_id: t.id.clone(),
                    title: title.clone(),
                    deadline_utc: t.deadline,
                    blocks: blocks.clone(),
                    block_id,
                },
                &mut current,
            )
            .map(Some)
        };
        if blocks.is_empty() {
            row["target"] = json!(resolve(None)?);
        } else {
            let mut slots = vec![];
            for b in blocks
                .iter()
                .filter(|b| r.view != View::Agenda || overlaps(b.span))
            {
                if slots.len() >= 16 {
                    row["more_blocks"] = json!(true);
                    break;
                }
                slots.push(json!({"start":stamp(b.span.start_utc())?,"end":stamp(b.span.end_utc())?,"target":resolve(Some(b.id.clone()))?}));
            }
            row["blocks"] = Value::Array(slots);
        }
        bytes += row.to_string().len();
        if bytes > 24_000 {
            break;
        }
        next = current;
        rows.push(row);
    }
    let mut result = json!({"total":total,"more":r.offset+rows.len()<total,"items":rows});
    if r.view == View::Agenda {
        result["free"] = gaps(range.ok_or(RANGE)?, occupied)?;
    }
    *draft = next;
    Ok(result)
}
