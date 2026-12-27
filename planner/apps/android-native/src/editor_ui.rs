use super::super::Result;
use super::{add, button_text, inflate, set_bool, set_text, view, Action, Card, Click, Page, Ui};
use jni::{objects::JObject, JNIEnv};
use planner_local_store::Store;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
struct Snapshot {
    initial: Vec<String>,
    values: Vec<String>,
    ids: Vec<Option<String>>,
    #[serde(default)]
    planning: bool,
    #[serde(default)]
    separate: Vec<bool>,
    #[serde(default)]
    alerts: bool,
}

impl Snapshot {
    fn decode(data: &str) -> Result<Self> {
        let mut item: Self = serde_json::from_str(data)?;
        if !item.planning {
            item.initial.extend([String::new(), String::new()]);
            item.values.extend([String::new(), String::new()]);
        }
        if item.values.len() < 9 + item.ids.len() * 2
            || item.values.len() % 2 == 0
            || item.initial.len() < 7
        {
            return Err("Неполный черновик".into());
        }
        if !item.alerts {
            for row in [&mut item.initial,&mut item.values] {
                row.extend(["alert".to_owned(),String::new()]);
            }
        }
        if item.values.len()<11+item.ids.len()*2{return Err("Неполный черновик".into())}
        Ok(item)
    }
}

impl Card {
    pub(super) fn recover(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        self.last_values = self.initial.clone();
        let Some(raw) = store.draft(&self.slot)? else {
            return Ok(());
        };
        let draft = Snapshot::decode(&raw)?;
        let copy = self.initial != draft.initial || self.slot.starts_with("copy:");
        if copy && self.id.is_some() {
            // Keep the old draft under a separate key before accepting new edits.
            store.move_draft_to_copy(&self.slot)?;
            return set_text(
                env,
                self.status.as_obj(),
                "Задача изменилась. Прежний ввод доступен в черновиках как копия.",
            );
        }
        let v = &draft.values;
        set_bool(env, self.done.as_obj(), "setChecked", v[0] == "true")?;
        for (field, value) in [
            &self.title,
            &self.note,
            &self.deadline,
            &self.start,
            &self.minutes,
            &self.check_input,
        ]
        .into_iter()
        .zip(&v[1..7])
        {
            set_text(env, field.as_obj(), value)?;
        }
        env.call_method(self.check_rows.as_obj(), "removeAllViews", "()V", &[])?;
        self.items.clear();
        let offset = 7 + draft.ids.len() * 2;
        set_text(env, self.project.as_obj(), &v[offset])?;
        set_text(env, self.tags.as_obj(), &v[offset + 1])?;
        env.call_method(self.more.as_obj(), "removeAllViews", "()V", &[])?;
        self.extra.clear();
        self.alert = v.last().and_then(|m|m.parse::<u16>().ok()).filter(|m|*m<=10080);
        for (index, pair) in v[offset + 2..v.len()-2].chunks_exact(2).enumerate() {
            let separate = draft.separate.get(index).copied().unwrap_or(false);
            env.with_local_frame(32, |env| self.extra(env, a, &pair[0], &pair[1], separate))?;
        }
        for (id, pair) in draft.ids.into_iter().zip(v[7..].chunks_exact(2)) {
            env.with_local_frame(16, |env| {
                self.add_check(
                    env,
                    a,
                    if copy { None } else { id },
                    pair[0].clone(),
                    pair[1] == "true",
                )
            })?;
        }
        self.last_values = v.clone();
        set_text(
            env,
            self.status.as_obj(),
            if copy {
                "Черновик восстановлен как новая задача."
            } else {
                "Черновик восстановлен"
            },
        )
    }

    pub(super) fn checkpoint(
        &mut self,
        env: &mut JNIEnv<'_>,
        store: &Store,
        force: bool,
    ) -> Result<bool> {
        if !force && self.checkpoint_at.elapsed() < Duration::from_millis(800) {
            return Ok(true);
        }
        self.checkpoint_at = Instant::now();
        let values = self.inputs(env)?;
        if values == self.last_values {
            return Ok(true);
        }
        // The note follows done and title in the existing draft format.
        if values.get(2) != self.last_values.get(2) {
            self.links.dirty = true;
        }
        self.discard_confirm = None;
        let dirty = values != self.initial;
        let result = if dirty {
            let data = Snapshot {
                planning: true,
                alerts:true,
                separate: self.extra.iter().map(|row| row.separate).collect(),
                initial: self.initial.clone(),
                values: values.clone(),
                ids: self.items.iter().map(|x| x.id.clone()).collect(),
            };
            store.put_draft(&self.slot, &serde_json::to_string(&data)?)
        } else {
            store.discard_draft(&self.slot)
        };
        if result.is_err() {
            set_text(
                env,
                self.status.as_obj(),
                "Не удалось записать черновик. Проверь свободное место.",
            )?;
            return Ok(false);
        }
        self.last_values = values;
        set_text(
            env,
            self.status.as_obj(),
            if dirty {
                "Черновик сохранён на устройстве"
            } else {
                ""
            },
        )?;
        Ok(true)
    }
}

impl Ui {
    pub fn checkpoint(&mut self, env: &mut JNIEnv<'_>, store: &Store) -> Result<()> {
        if let Some(note) = self.note.as_mut(){note.checkpoint(env,store,true)?;}
        if let Some(card) = self.card.as_mut() {
            card.checkpoint(env, store, true)?;
        }
        Ok(())
    }

    pub(super) fn editor_lists(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
        trash: bool,
    ) -> Result<()> {
        let title = view(env, a, root, "collection_title")?;
        let info = view(env, a, root, "collection_info")?;
        let list = view(env, a, root, "collection_items")?;
        set_text(
            env,
            &title,
            if trash {
                "Корзина"
            } else {
                "Черновики"
            },
        )?;
        let mut rows = Vec::new();
        if trash {
            for (id, title) in store.trash_entries()? {
                rows.push((format!("Восстановить · {title}"), Action::Restore(id)));
            }
        } else {
            let hidden = store.hidden_tasks()?;
            for (slot, payload) in store.drafts()? {
                let Ok(data) = Snapshot::decode(&payload) else {
                    continue;
                };
                let target = if let Some(id) = slot.strip_prefix("edit:") {
                    if hidden.contains(id) {
                        continue;
                    }
                    if store.task_plan(id).is_ok() {
                        Page::Card(Some(id.into()))
                    } else {
                        Page::Copy(slot)
                    }
                } else if let Some(id) = slot.strip_prefix("child:") {
                    if hidden.contains(id) {
                        continue;
                    }
                    if store.task_plan(id).is_ok() {
                        Page::NewSubtask(id.into())
                    } else {
                        Page::Copy(slot)
                    }
                } else if slot == "new" {
                    Page::Card(None)
                } else {
                    Page::Copy(slot)
                };
                let title = data.values[1].trim();
                rows.push((
                    if title.is_empty() {
                        "Без названия".into()
                    } else {
                        title.into()
                    },
                    Action::Push(target),
                ));
            }
        }
        let message=match (trash,rows.is_empty()) {
            (true,true)=>"Корзина пуста.",
            (true,false)=>"Восстановление вернёт задачу и её подзадачи. Целый перенос можно вернуть через «Импорт задач». При сверке папки передаётся и состояние корзины.",
            (false,true)=>"Нет незавершённых правок.",
            (false,false)=>"Открой карточку, чтобы продолжить. Черновики включаются в защищённую копию.",
        };
        const SIZE:usize=40;
        let count=rows.len();
        let start=self.list_offset.min(count.saturating_sub(1)/SIZE*SIZE);
        self.list_offset=start;
        let end=(start+SIZE).min(count);
        let mut page=rows.into_iter().skip(start).take(SIZE).collect::<Vec<_>>();
        if count>SIZE{
            set_text(env,&info,&format!("{}\n{message}", crate::filters::page_caption(start, end, count)))?;
            if start>0{page.insert(0,("‹  Предыдущие".into(),Action::ListOffset(start-SIZE)));}
            if end<count{page.push(("Следующие  ›".into(),Action::ListOffset(end)));}
        }else{set_text(env, &info, message)?;}
        for (label, action) in page {
            env.with_local_frame(16, |env| -> Result<()> {
                let button = inflate(env, a, "task_row")?;
                button_text(env, &button, &label)?;
                add(env, &list, &button)?;
                self.clicks.push(Click {
                    button: env.new_global_ref(button)?,
                    action,
                });
                Ok(())
            })?;
        }
        Ok(())
    }
}
