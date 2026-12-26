use super::{sqlite_preview::Table, Store};
use planner_domain::{CardDraft, Title};
use serde_json::Value;
use std::{collections::HashMap, sync::atomic::AtomicBool};
type R<T> = Result<T, &'static str>;
struct Row {
    title: Title,
    body: String,
    done: bool,
}
pub struct Batch {
    rows: Vec<Row>,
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
fn flag(v: &Value) -> Option<bool> {
    match v {
        Value::Null => Some(false),
        Value::Bool(b) => Some(*b),
        _ => match v
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string())
            .trim()
            .to_lowercase()
            .as_str()
        {
            "1" | "true" | "yes" | "done" | "completed" => Some(true),
            "0" | "false" | "no" | "" | "open" | "active" => Some(false),
            _ => None,
        },
    }
}
impl Batch {
    pub fn prepare(tables: &[&Table], stop: &AtomicBool) -> R<Self> {
        let mut found = tables.iter().copied().filter(|t| {
            matches!(
                key(&t.name).as_str(),
                "task"
                    | "tasks"
                    | "taskentity"
                    | "taskentities"
                    | "tasktable"
                    | "tbltasks"
                    | "todo"
                    | "todos"
                    | "todoitems"
                    | "задачи"
                    | "задача"
            )
        });
        let t = found
            .next()
            .ok_or("Не нашёл таблицу задач. Открой «Обзор» и проверь названия таблиц.")?;
        if found.next().is_some() {
            return Err("Найдено несколько таблиц задач. Нужна база с одной таблицей задач.");
        }
        let title = col(
            t,
            &[
                "title",
                "tasktitle",
                "name",
                "taskname",
                "summary",
                "content",
                "text",
                "название",
            ],
        )
        .ok_or("Не нашёл столбец названия задачи. Проверь «Обзор».")?;
        let body = col(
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
            ],
        );
        let done = col(
            t,
            &[
                "done",
                "isdone",
                "completed",
                "iscompleted",
                "iscomplete",
                "finished",
                "isfinished",
                "checked",
                "ischecked",
                "выполнено",
            ],
        );
        let deleted = col(
            t,
            &["deleted", "isdeleted", "istrashed", "intrash", "isremoved"],
        );
        let mut rows = Vec::new();
        let mut bytes = 0;
        let total = t.scan_for_agent(stop, |_, cells| {
            if deleted.is_some_and(|i| flag(&cells[i]) != Some(false)) {
                return Ok(());
            }
            let Some(s) = cells[title].as_str() else {
                return Ok(());
            };
            let Ok(title) = Title::parse(&s.replace(['\r', '\n'], " ")) else {
                return Ok(());
            };
            let body = match body.map(|i| &cells[i]) {
                None | Some(Value::Null) => "",
                Some(Value::String(b)) if !b.contains('\0') => b,
                _ => return Ok(()),
            };
            let Some(done) = done.map_or(Some(false), |i| flag(&cells[i])) else {
                return Ok(());
            };
            bytes += title.as_str().len() + body.len();
            if rows.len() >= 25000 || bytes > 24 * 1024 * 1024 {
                return Err(
                    "Больше 25 000 задач или 24 МБ текста. Раздели базу. Ничего не добавлено.",
                );
            }
            rows.push(Row {
                title,
                body: body.into(),
                done,
            });
            Ok(())
        })?;
        if rows.is_empty() {
            return Err("Нет подходящих задач. Проверь заголовки и статусы в «Обзоре».");
        }
        let label = |c: Option<usize>| c.map_or("нет", |i| t.columns[i].as_str());
        let examples = rows
            .iter()
            .take(3)
            .map(|r| {
                format!(
                    "• {}",
                    r.title.as_str().chars().take(60).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let closed = rows.iter().filter(|r| r.done).count();
        let preview=format!("{} · строк {total}\nОткрытых {} · завершённых {closed}\nПропущено {} (удалённые или неподходящие)\n\nНазвание — {}\nОписание — {}\nВыполнение — {}\nУдаление — {}\n\n{examples}\n\nЕсли поля статуса нет, задачи считаются открытыми. Сроки, проекты, связи и напоминания не переносятся. Совпадения по названию и описанию пропускаются. При включённой синхронизации задачи попадут в очередь.",t.name,rows.len()-closed,total-rows.len() as u64,t.columns[title],label(body),label(done),label(deleted));
        Ok(Self { rows, preview })
    }
    pub fn apply(&self, store: &mut Store) -> R<(usize, usize)> {
        const ERR: &str = "Не удалось записать задачи. Импорт отменён.";
        let tx = store
            .0
            .transaction_with_behavior(super::TransactionBehavior::Immediate)
            .map_err(|_| ERR)?;
        let mut existing = HashMap::new();
        for t in super::read_tasks(&tx).map_err(|_| ERR)? {
            *existing.entry((t.title, t.body_md)).or_insert(0usize) += 1;
        }
        let mut added = 0;
        for r in &self.rows {
            let title = r.title.as_str();
            if let Some(n) = existing.get_mut(&(title.to_owned(), r.body.clone())) {
                if *n > 0 {
                    *n -= 1;
                    continue;
                }
            }
            Store::write_card(
                &tx,
                CardDraft {
                    id: None,
                    title: Title::parse(title)?,
                    body_md: r.body.clone(),
                    done: r.done,
                    deadline_utc: None,
                    block: None,
                    checklist: vec![],
                    parent_id: None,
                },
                None,
                None,
                None,
            )
            .map_err(|_| ERR)?;
            added += 1;
        }
        tx.commit().map_err(|_| ERR)?;
        Ok((added, self.rows.len() - added))
    }
}

pub fn is_transfer(text: &str) -> bool {
    let s = text.to_lowercase();
    s.contains("задач")
        && ["перенес", "перенос", "импортир", "перетащ", "скопир"]
            .iter()
            .any(|v| s.contains(v))
        && !["не перен", "не импорт", "как ", "?", "только ", "не скопир"]
            .iter()
            .any(|v| s.contains(v))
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
    }
}
