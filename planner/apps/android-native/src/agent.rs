//! One user-initiated, stateless Responses turn. The host resolves capabilities,
//! never the model. No write handle, global file search or shell is exposed.
//! Only reads continue automatically. A proposal ends the loop at a native review.
#[path = "agent_planner.rs"]
mod planner;
#[path = "agent_schema.rs"]
mod schema;

use crate::{
    chat::{Completion, STOPPED},
    conversation::Draft,
    database_agent,
    document::Document,
    full_analysis::Update,
    plan_memory::Memo,
    proposal, time,
};
use planner_local_store::{task_import::Batch, Store};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};
type R<T> = Result<T, &'static str>;
const INVALID: &str = "Не удалось проверить параметры действия. Ничего не изменено.";
const LIMIT: &str = "Достигнут предел шагов этого запроса. Уточни задачу. Ничего не изменено.";
const FILE: &str = "Нет подходящего файла в этом сообщении.";
const MAX_STEPS: usize = 6;
const MAX_FEEDBACK: usize = 128 * 1024;
const MAX_REPLAY: usize = 512 * 1024;

/// Local provenance, derived from actual successful reads. Never store raw
/// tool output, search text, IDs, inferred claims or filenames in this label.
#[derive(Clone, Copy, Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Sources(u8);
impl Sources {
    fn record(&mut self, call: &Call<'_>, data: &Value) -> bool {
        if data.get("error").is_some() {
            return false;
        }
        let mask = match call.name {
            "read_planner" => match call.args["view"].as_str() {
                Some("agenda") => 2,
                Some("notes") => 4,
                _ => 1,
            },
            "read_tables"
                if data["results"]
                    .as_array()
                    .is_some_and(|entries| entries.iter().any(|v| v.get("error").is_none())) =>
            {
                8
            }
            "inspect_import" if data.get("comparison").is_some() => 17,
            "inspect_import" => 16,
            _ => return false,
        };
        self.0 |= mask;
        true
    }
    pub fn label(self) -> Option<String> {
        let names = [
            (1, "задачи"),
            (2, "расписание"),
            (4, "заметки"),
            (8, "таблицы"),
            (16, "проверка импорта"),
        ];
        let used = names
            .into_iter()
            .filter_map(|(flag, name)| (self.0 & flag != 0).then_some(name))
            .collect::<Vec<_>>();
        (!used.is_empty()).then(|| format!("Источники · {}", used.join(", ")))
    }
}
pub(crate) enum Reply {
    Text(String, Sources),
    Access(Box<Paused>),
    Plan(Memo, Sources),
    Import(Box<Batch>, bool),
}

fn parse_time(s: &str) -> Option<i64> {
    time::parse(s).ok().flatten()
}

fn prepare(doc: &Document, stop: &AtomicBool) -> R<Batch> {
    if stop.load(Ordering::Acquire) {
        return Err(STOPPED);
    }
    if let Some(raw) = doc.list_text() {
        let text = planner_local_store::PortableImport::preview_lines(raw)
            .map_err(|_| "Не удалось прочитать список. Выбери TXT с одной задачей на строку.")?;
        return Batch::from_list(&text);
    }
    if doc.tables().next().is_none() {
        return Err(FILE);
    }
    Batch::prepare_local(&doc.tables().collect::<Vec<_>>(), stop, parse_time)
}
fn compare(batch: Batch, doc: &Document, db: &Store) -> R<Batch> {
    let mut b = batch.compare(db)?;
    let warnings = doc
        .archive
        .as_ref()
        .filter(|a| !a.skipped.is_empty())
        .map_or(String::new(), |a| format!("{}\n\n", a.skipped));
    b.preview = format!("{}\n{warnings}{}", doc.label, b.preview);
    Ok(b)
}
pub fn preview(doc: &Document, stop: &AtomicBool, db: &Store) -> R<Batch> {
    compare(prepare(doc, stop)?, doc, db)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportRequest {
    #[serde(default)]
    compare_with_plan: bool,
    mapping: Option<planner_local_store::task_import::ColumnMap>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRequest {
    actions: Vec<Value>,
    #[serde(default)]
    continue_after: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferRequest {
    #[serde(default)]
    continue_after: bool,
}

/// Lifetime is one message, including any follow-up tool calls in the worker.
/// The only input document is the one the user attached to this message.
pub struct Session<'a> {
    pub db: &'a Store,
    pub doc: Option<&'a Document>,
    pub stop: &'a AtomicBool,
    pub access: bool,
    pub receipt: Option<(i64, i64)>,
    pub targets: Draft,
    pub resumed: Option<Box<Paused>>,
}

/// A suspended lookup stays only in the current chat's memory. Hold just
/// Responses items from this step, not the original upload, account or token.
/// Granting permission must not re-run inference to rediscover the same call.
pub struct Paused {
    model: Value,
    prior: Vec<Value>,
    sources: Sources,
    next: Completion,
    calls: HashSet<String>,
    budget: usize,
    replay: usize,
    preview: Option<R<Batch>>,
}
enum Step {
    Data(Value),
    End(Reply),
}
struct Call<'a> {
    id: &'a str,
    name: &'a str,
    args: Value,
}
impl<'a> Call<'a> {
    fn parse(item: &'a Value) -> R<Self> {
        if item["status"].as_str().is_some_and(|s| s != "completed") {
            return Err(INVALID);
        }
        let id = item["call_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .ok_or(INVALID)?;
        let name = item["name"].as_str().ok_or(INVALID)?;
        let data = item["arguments"]
            .as_str()
            .filter(|s| s.len() <= 16384)
            .ok_or(INVALID)?;
        let args: Value = serde_json::from_str(data).map_err(|_| INVALID)?;
        if !args.is_object() {
            return Err(INVALID);
        }
        Ok(Self { id, name, args })
    }
    fn stage(&self) -> R<&'static str> {
        Ok(match self.name {
            "read_planner" => match self.args["view"].as_str() {
                Some("agenda") => "Проверяю занятость и свободное время…",
                Some("notes") => "Ищу в разрешённых заметках…",
                Some("details") => "Сверяю описание и подзадачи…",
                _ => "Ищу задачи в планировщике…",
            },
            "read_tables" => "Проверяю данные в таблицах…",
            "inspect_import" => "Проверяю задачи и связи в файле…",
            "prepare_import" => "Сверяю задачи с планировщиком…",
            "propose_plan" => "Проверяю план перед подтверждением…",
            _ => return Err(INVALID),
        })
    }
}
impl Session<'_> {
    fn check(&self) -> R<()> {
        if self.stop.load(Ordering::Acquire) {
            Err(STOPPED)
        } else {
            Ok(())
        }
    }
    fn execute(
        &mut self,
        call: &Call<'_>,
        batch: &mut Option<R<Batch>>,
        sources: Sources,
    ) -> R<Step> {
        self.check()?;
        match call.name {
            "read_planner" => {
                if !self.access {
                    return Err(INVALID);
                }
                planner::read(
                    self.db,
                    &mut self.targets,
                    call.args.clone(),
                    time::now(),
                    self.receipt,
                )
                .map(Step::Data)
            }
            "read_tables" => {
                let doc = self.doc.ok_or(FILE)?;
                let tables = doc.tables().collect::<Vec<_>>();
                if tables.is_empty() {
                    return Err(FILE);
                }
                database_agent::execute(&tables, &call.args).map(Step::Data)
            }
            "inspect_import" => {
                let doc = self.doc.ok_or(FILE)?;
                // A rejected replacement must invalidate the previously inspected
                // batch. Never silently fall back to another table at review.
                *batch = Some(Err(INVALID));
                let request: ImportRequest =
                    serde_json::from_value(call.args.clone()).map_err(|_| INVALID)?;
                let checked = if let Some(map) = request.mapping {
                    Batch::prepare_mapped(
                        &doc.tables().collect::<Vec<_>>(),
                        &map,
                        self.stop,
                        parse_time,
                    )
                } else {
                    prepare(doc, self.stop)
                };
                let totals = checked.as_ref().map_err(|e| *e).and_then(|b| {
                    let mut value = b.totals();
                    if request.compare_with_plan {
                        if !self.access {
                            return Err(INVALID);
                        }
                        value["comparison"] = b.compare_visible(self.db)?;
                    }
                    Ok(value)
                });
                *batch = Some(checked);
                totals.map(Step::Data)
            }
            "prepare_import" => {
                let opts: TransferRequest =
                    serde_json::from_value(call.args.clone()).map_err(|_| INVALID)?;
                let doc = self.doc.ok_or(FILE)?;
                let b = match batch.take() {
                    Some(Ok(b)) => b,
                    Some(Err(e)) => {
                        *batch = Some(Err(e));
                        return Err(e);
                    }
                    None => prepare(doc, self.stop)?,
                };
                self.check()?;
                Ok(Step::End(Reply::Import(
                    Box::new(compare(b, doc, self.db)?),
                    opts.continue_after,
                )))
            }
            "propose_plan" => {
                let requested: PlanRequest =
                    serde_json::from_value(call.args.clone()).map_err(|_| INVALID)?;
                let changes = proposal::resolve(
                    &Value::Array(requested.actions).to_string(),
                    &self.targets,
                    parse_time,
                )?;
                // Duplicate / busy-slot feedback itself reveals information.
                // Without access, check those locally only at confirmation.
                if self.access {
                    self.db.check_plan(&changes, time::now())?;
                }
                let mut memo = Memo::capture(&changes).ok_or(INVALID)?;
                memo.continue_after = requested.continue_after;
                Ok(Step::End(Reply::Plan(memo, sources)))
            }
            _ => Err(INVALID),
        }
    }

    pub fn run(
        mut self,
        mut body: Value,
        mut request: impl FnMut(&Value, &mut dyn FnMut(Update)) -> R<Completion>,
        mut show: impl FnMut(Update),
    ) -> R<Reply> {
        self.check()?;
        let tables = self
            .doc
            .into_iter()
            .flat_map(Document::tables)
            .collect::<Vec<_>>();
        let transfer = !tables.is_empty() || self.doc.is_some_and(|d| d.list_text().is_some());
        let mut instructions = body["instructions"].as_str().ok_or(INVALID)?.to_owned();
        if !tables.is_empty() {
            let wal = self
                .doc
                .and_then(|d| d.archive.as_ref())
                .is_some_and(|a| a.wal);
            database_agent::attach_catalog(&mut body, &tables, wal);
            instructions.push_str(&format!(
                "\n{}\n{}",
                database_agent::RULES,
                database_agent::FINAL_NOTE
            ));
        }
        if transfer {
            instructions.push('\n');
            instructions.push_str(schema::IMPORT);
        }
        instructions.push_str(if self.access {
            "\nДоступ к плану для поиска предоставлен."
        } else {
            "\nДля поиска в плане приложение спросит согласие при вызове read_planner."
        });
        body["instructions"] = json!(instructions);
        body["tools"] = Value::Array(schema::tools(!tables.is_empty(), transfer));
        body["parallel_tool_calls"] = json!(false);
        let mut calls = HashSet::new();
        let mut budget = MAX_FEEDBACK;
        let mut replay = MAX_REPLAY;
        let mut preview = None;
        let mut held = None;
        let mut sources = Sources::default();
        let prefix = body["input"].as_array().ok_or(INVALID)?.len();
        if let Some(paused) = self.resumed.take() {
            if !self.access || body["model"] != paused.model {
                return Err("Условия запроса изменились. Отправь вопрос заново.");
            }
            calls = paused.calls;
            budget = paused.budget;
            replay = paused.replay;
            preview = paused.preview;
            sources = paused.sources;
            body["input"]
                .as_array_mut()
                .ok_or(INVALID)?
                .extend(paused.prior);
            held = Some(paused.next);
        }
        for turn in calls.len()..=MAX_STEPS {
            self.check()?;
            if turn == MAX_STEPS {
                body["tool_choice"] = json!("none");
                body["instructions"]=json!(format!("{instructions}\nЛимит шагов. Дай ответ по уже полученным данным. Опиши, что осталось. Изменений нет."));
            }
            let reply = match held.take() {
                Some(lookup) => lookup,
                None => request(&body, &mut show)?,
            };
            self.check()?;
            if reply.output.iter().any(|item| {
                !matches!(
                    item["type"].as_str(),
                    Some("function_call" | "message" | "reasoning")
                ) || item
                    .get("status")
                    .is_some_and(|s| !s.is_null() && s != "completed")
                    || (item["type"] == "message"
                        && item.get("role").is_some_and(|r| r != "assistant"))
            }) {
                return Err(INVALID);
            }
            let mut invocations = reply.output.iter().filter(|v| v["type"] == "function_call");
            let Some(item) = invocations.next() else {
                if reply.text.trim().is_empty() || reply.text.contains("<dayvector>") {
                    return Err(INVALID);
                }
                return Ok(Reply::Text(reply.text, sources));
            };
            if turn == MAX_STEPS || invocations.next().is_some() {
                return Err(INVALID);
            }
            let call = Call::parse(item)?;
            if calls.contains(call.id)
                || !body["tools"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|t| t["name"] == call.name))
            {
                return Err(INVALID);
            }
            let status = call.stage()?;
            let size = serde_json::to_vec(&reply.output)
                .map_err(|_| INVALID)?
                .len();
            if size > replay {
                return Err(LIMIT);
            }
            let needs_plan = call.name == "read_planner"
                || (call.name == "inspect_import" && call.args["compare_with_plan"] == true);
            if needs_plan && !self.access {
                let prior = body["input"]
                    .as_array_mut()
                    .ok_or(INVALID)?
                    .split_off(prefix);
                return Ok(Reply::Access(Box::new(Paused {
                    model: body["model"].take(),
                    prior,
                    sources,
                    next: reply,
                    calls,
                    budget,
                    replay,
                    preview,
                })));
            }
            calls.insert(call.id.to_owned());
            show(Update::Action(status.into()));
            let before = (call.name == "read_planner").then_some(self.targets.items.len());
            let result = self.execute(&call, &mut preview, sources);
            self.check()?;
            let data = match result {
                Ok(Step::End(answer)) => return Ok(answer),
                Ok(Step::Data(data)) => data,
                Err(message) => json!({"error":message,"applied":false}),
            };
            let mut content = data.to_string();
            let received = content.len() <= budget && sources.record(&call, &data);
            if content.len() > budget {
                if let Some(len) = before {
                    self.targets.items.truncate(len);
                }
                content =
                    json!({"error":"Лимит данных этого запроса. Ответь по собранным данным."})
                        .to_string();
            }
            budget = budget.checked_sub(content.len()).ok_or(LIMIT)?;
            let output = json!({"type":"function_call_output","call_id":call.id,"output":content});
            // Keep stateless Responses reasoning items opaque. They never enter
            // the local transcript and are only replayed to this same endpoint.
            replay -= size;
            let input = body["input"].as_array_mut().ok_or(INVALID)?;
            input.extend(reply.output);
            input.push(output);
            show(Update::Action(format!(
                "Шаг {} · {}",
                turn + 1,
                if received {
                    "проверяю результат…"
                } else {
                    "уточняю параметры…"
                }
            )));
        }
        Err(LIMIT)
    }
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
