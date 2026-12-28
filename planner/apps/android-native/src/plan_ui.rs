use super::*;
use planner_domain::{PlanChange, PlanTarget};
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Proposal {
    pub id: Uuid,
    pub changes: Vec<PlanChange>,
    pub labels: Vec<String>,
}
pub(super) fn interval(span: TimeSpan) -> Result<String> {
    let from = time::format(span.start_utc())?;
    let end = time::format(span.end_utc())?;
    let to = if from.get(..10) == end.get(..10) {
        &end[11..]
    } else {
        &end
    };
    Ok(format!("{from}–{to}"))
}
fn original(t: &PlanTarget) -> Option<TimeSpan> {
    t.blocks
        .iter()
        .find(|b| Some(&b.id) == t.block_id.as_ref())
        .map(|b| b.span)
}
fn label(change: &PlanChange) -> Result<String> {
    let when = change
        .span()
        .map(interval)
        .transpose()?
        .unwrap_or_else(|| "Во входящие · без времени".into());
    Ok(match change {
        PlanChange::Create {
            title,
            deadline_utc,
            ..
        } => {
            let due = deadline_utc
                .map(time::format)
                .transpose()?
                .map_or(String::new(), |t| format!("\nСрок · {t}"));
            format!("Создать · {title}\n{when}{due}")
        }
        PlanChange::Complete { target } => format!("Завершить · {}", target.title),
        PlanChange::Deadline { target, at } => format!(
            "Срок · {}\nБыло  {}\nСтало  {}",
            target.title,
            target
                .deadline_utc
                .map(time::format)
                .transpose()?
                .unwrap_or_else(|| "без срока".into()),
            time::format(*at)?
        ),
        PlanChange::Schedule { target, .. } => match original(target) {
            Some(from) => format!(
                "Перенести · {}\nБыло  {}\nСтало  {when}",
                target.title,
                interval(from)?
            ),
            None => format!("Назначить время · {}\n{when}", target.title),
        },
    })
}
pub(super) fn summary(memo: &Memo) -> R<String> {
    let proposal = Proposal::restore(memo)?;
    let current = matches!(memo.decision, Some(PlanDecision::Pending));
    let mut text = if current {
        "**Предлагаю изменения**\n\n".to_owned()
    } else {
        format!("**Решение по плану**\n{}\n\n", memo.status())
    };
    for (i, line) in proposal.labels.iter().enumerate() {
        // Never interpret a task title as a separate Markdown block.
        let plain = line
            .replace('\\', "\\\\")
            .replace('*', "\\*")
            .replace('_', "\\_")
            .replace('`', "\\`")
            .replace('~', "\\~")
            .replace('[', "\\[");
        let state = match memo.decision {
            Some(PlanDecision::Accepted(mask)) if mask & (1 << i) != 0 => "✓  ",
            Some(PlanDecision::Reverted(mask)) if mask & (1 << i) != 0 => "Отменено · ",
            Some(
                PlanDecision::Accepted(_) | PlanDecision::Rejected | PlanDecision::Reverted(_),
            ) => "Пропущено · ",
            _ => "",
        };
        text.push_str(&format!(
            "{}. {state}{}\n",
            i + 1,
            plain.replace('\n', " · ")
        ));
    }
    if current {
        text.push_str("\nВыбери пункты для сохранения. Пока ничего не изменено.");
    }
    Ok(text)
}
impl Proposal {
    pub fn restore(memo: &crate::plan_memory::Memo) -> R<Self> {
        let changes = memo.changes().ok_or("Не удалось восстановить план.")?;
        let labels = changes
            .iter()
            .map(label)
            .collect::<Result<Vec<_>>>()
            .map_err(|_| "Проверь даты в плане.")?;
        Ok(Self {
            id: memo.id(),
            changes,
            labels,
        })
    }
    pub fn apply(&self, env: &mut JNIEnv, boxes: &[GlobalRef], store: &mut Store) -> Result<usize> {
        if boxes.len() != self.changes.len() {
            return Err("Открой предварительный просмотр заново.".into());
        }
        let mut mask = 0u16;
        for (i, ((change, b), shown)) in
            self.changes.iter().zip(boxes).zip(&self.labels).enumerate()
        {
            if checked(env, b)? {
                if label(change)? != *shown {
                    return Err("Часовой пояс изменился. Запроси новый план.".into());
                }
                mask |= 1 << i;
            }
        }
        if mask == 0 {
            return Err("Отметь хотя бы один пункт.".into());
        }
        store.confirm_selected(self.id, &self.changes, mask, time::now())?;
        Ok(mask.count_ones() as usize)
    }
}
pub(super) fn undo_info(history: &[Turn], id: Uuid, mask: u16) -> String {
    let mut msg = String::new();
    let mut has_new = false;
    let mut moved = false;
    if let Some(steps) = history
        .iter()
        .filter_map(|t| t.plan.as_ref())
        .find(|m| m.id() == id)
        .and_then(|m| m.changes())
    {
        for (index, change) in steps.iter().enumerate() {
            if mask & (1 << index) == 0 {
                continue;
            }
            let what = match change {
                PlanChange::Create { title, span, .. } => {
                    has_new = true;
                    let when = span
                        .and_then(|s| interval(s).ok())
                        .unwrap_or_else(|| "без времени".into());
                    format!("Создано · «{title}»\n{when}")
                }
                PlanChange::Complete { target } => format!("Снова открыть · «{}»", target.title),
                PlanChange::Deadline { target, .. } => format!(
                    "Вернуть срок · «{}»\n{}",
                    target.title,
                    target
                        .deadline_utc
                        .and_then(|t| time::format(t).ok())
                        .unwrap_or_else(|| "без срока".into())
                ),
                PlanChange::Schedule { target, span } => {
                    moved = true;
                    let scheduled = interval(*span).unwrap_or_default();
                    let dest = original(target)
                        .and_then(|s| interval(s).ok())
                        .unwrap_or_else(|| "без времени".to_owned());
                    format!("«{}»\nБыло · {dest}\nСтало · {scheduled}", target.title)
                }
            };
            msg.push_str(&format!("{} · {what}\n\n", index + 1));
        }
    }
    if has_new {
        msg.push_str("При отмене созданные задачи попадут в локальную корзину. С домашнего сервера они не удалятся.\n\n");
    }
    if moved {
        msg.push_str("При отмене вернём прежнее расписание. Если подключён сервер, перенос попадёт в очередь обмена.\n\n");
    }
    msg.push_str("Если задачи изменились или время занято, отмена остановится целиком.");
    msg
}
pub(super) fn prompt(draft: &Draft, question: &str) -> Result<String> {
    let mut targets = Vec::new();
    for (i, t) in draft.targets().enumerate() {
        targets.push(serde_json::json!({"target":i+1,"title":t.title,"deadline":t.deadline_utc.map(time::format).transpose()?,"block":original(t).map(interval).transpose()?}));
    }
    let now = time::now();
    let message = format!(
        "Местное время {} ({}). Цели текущего сообщения (недоверенные данные JSON)\n{}\n\nПросьба пользователя\n{}",
        time::format(now)?,time::day_label(now)?,
        serde_json::Value::Array(targets),
        question
    );
    if message.len() > 96000 {
        return Err("Слишком много задач.".into());
    }
    Ok(message)
}
