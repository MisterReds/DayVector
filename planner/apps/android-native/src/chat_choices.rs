use super::*;
use crate::context_picker::{Filter, Section};

pub(super) const SECTIONS: [(&str, Section); 5] = [
    ("plan_all", Section::All),
    ("plan_chosen", Section::Picked),
    ("plan_tasks", Section::Tasks),
    ("plan_days", Section::Days),
    ("plan_notes", Section::Notes),
];
#[derive(Default)]
pub(super) struct Choices {
    pub(super) filter: Filter,
    pub(super) list: Vec<Item>,
}
pub(super) fn attachments(store: &Store, selected: Option<i64>) -> Result<Vec<Item>> {
    let today = time::day(time::now())?;
    let tomorrow = time::day(today.end_utc())?;
    let mut dates = vec![(today, "Сегодня".to_string()), (tomorrow, "Завтра".into())];
    if let Some(at) = selected {
        let date = time::day(at)?;
        if date != today && date != tomorrow {
            dates.insert(0, (date, time::format(at)?[..10].to_string()));
        }
    }
    let mut rows = vec![Vec::new(); dates.len()];
    let mut choices = Vec::new();
    let mut singles = Vec::new();
    for task in store.chat_tasks()? {
        let blocks: Arc<[planner_domain::TimeBlock]> = task.blocks.into();
        let target = |block_id| PlanTarget {
            task_id: task.id.clone(),
            deadline_utc: task.deadline,
            title: task.title.clone(),
            blocks: blocks.clone(),
            block_id,
        };
        let deadline = if let Some(at) = task.deadline {
            format!("\nСрок · {}", time::short_date(at)?)
        } else {
            String::new()
        };
        if blocks.is_empty() && !task.done {
            singles.push(Item {
                key: format!("task-{}", task.id),
                title: task.title.clone(),
                text: format!("Без времени · {}{deadline}", task.title),
                targets: vec![target(None)],
            });
        }
        for b in blocks.iter() {
            if !task.done {
                singles.push(Item {
                    key: format!("block-{}", b.id),
                    title: task.title.clone(),
                    text: format!("{}\n{}{deadline}", task.title, plan_ui::interval(b.span)?),
                    targets: vec![target(Some(b.id.clone()))],
                });
            }
            for ((day, _), lines) in dates.iter().zip(&mut rows) {
                if b.span.start_utc() >= day.end_utc() || b.span.end_utc() <= day.start_utc() {
                    continue;
                }
                let line = format!(
                    "{}–{} {}{}",
                    time::clock(b.span.start_utc())?,
                    time::clock(b.span.end_utc())?,
                    if task.done { "✓ " } else { "" },
                    task.title
                );
                lines.push((
                    b.span.start_utc(),
                    line,
                    (!task.done).then(|| target(Some(b.id.clone()))),
                ));
            }
        }
    }
    for ((day, label), mut lines) in dates.into_iter().zip(rows) {
        if lines.is_empty() {
            continue;
        }
        lines.sort_by_key(|x| x.0);
        let text = lines
            .iter()
            .map(|x| x.1.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        choices.push(Item {
            key: format!("day-{}", day.start_utc()),
            targets: lines.into_iter().filter_map(|x| x.2).collect(),
            title: label.clone(),
            text: format!("{label} · {}\n{text}", time::day_label(day.start_utc())?),
        });
    }
    for n in store.entries(EntryFilter::Allowed, "")? {
        if n.allowed && !n.archived {
            choices.push(Item {
                key: n.id,
                targets: vec![],
                title: n.content.title.clone(),
                text: format!("«{}»\n{}", n.content.title, n.content.body),
            });
        }
    }
    choices.append(&mut singles);
    Ok(choices)
}

impl Views {
    pub(super) fn refresh_context(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        section: Option<Section>,
        clear: bool,
    ) -> Result<()> {
        self.capture_choices(env)?;
        self.choice_page = 0;
        let query = named_ref(env, a, self.root.as_obj(), "plan_query")?;
        if let Some(group) = section {
            self.choices.filter.section = group;
        }
        if clear || section == Some(Section::Picked) {
            set_text(env, query.as_obj(), "")?;
        }
        self.choices.filter.query = text(env, &query)?.trim().to_owned();
        Ok(())
    }
    pub(super) fn render_choices(
        &self,
        env: &mut JNIEnv,
        a: &JObject,
        clicks: &mut Vec<Click>,
    ) -> Result<Vec<(Item, bool)>> {
        const N: usize = 40;
        let filter = &self.choices.filter;
        let root = self.root.as_obj();
        let list = filter.matches(&self.choices.list, &self.picked);
        let total = list.len();
        let start = self.choice_page.min(total.saturating_sub(1) / N * N);
        let end = (start + N).min(total);
        for (id, which) in SECTIONS {
            let button = view(env, a, root, id)?;
            set_bool(env, &button, "setSelected", filter.section == which)?;
        }
        let message = if total == 0 && filter.section == Section::Picked {
            "Пока ничего не выбрано".to_string()
        } else if total == 0 {
            "Совпадений нет. Измени запрос или раздел.".to_string()
        } else if total > N {
            crate::filters::page_caption(start, end, total)
        } else {
            format!("Найдено · {total}")
        };
        dawn::field(env, a, root, "plan_matches", &message)?;
        if total > N {
            for (label, offset) in [
                ("‹  Предыдущие", start.saturating_sub(N)),
                ("Следующие  ›", end),
            ] {
                if offset == start || offset >= total {
                    continue;
                }
                let b = inflate(env, a, "chat_model")?;
                button_text(env, &b, label)?;
                let column = view(env, a, root, "chat_options")?;
                add(env, &column, &b)?;
                clicks.push(Click {
                    button: env.new_global_ref(b)?,
                    action: Action::Chat(Command::ChoicePage(offset)),
                });
            }
        }
        Ok(list
            .into_iter()
            .skip(start)
            .take(N)
            .map(|it| (it.clone(), self.picked.contains(it)))
            .collect())
    }
}
