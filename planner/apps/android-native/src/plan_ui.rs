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
        PlanChange::Create { title, .. } => format!("Создать · {title}\n{when}"),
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
impl Proposal {
    pub fn parse(raw: &str, draft: &Draft) -> R<Option<Self>> {
        let changes = crate::proposal::decode(raw, draft, |v| time::parse(v).ok().flatten())?;
        if changes.is_empty() {
            return Ok(None);
        }
        let labels = changes
            .iter()
            .map(label)
            .collect::<Result<Vec<_>>>()
            .map_err(|_| "Проверь даты в плане.")?;
        Ok(Some(Self {
            id: Uuid::new_v4(),
            changes,
            labels,
        }))
    }
    pub fn apply(&self, env: &mut JNIEnv, boxes: &[GlobalRef], store: &mut Store) -> Result<usize> {
        if boxes.len() != self.changes.len() {
            return Err("Открой предварительный просмотр заново.".into());
        }
        let mut selected = Vec::new();
        for ((change, b), shown) in self.changes.iter().zip(boxes).zip(&self.labels) {
            if checked(env, b)? {
                if label(change)? != *shown {
                    return Err("Часовой пояс изменился. Запроси новый план.".into());
                }
                selected.push(change.clone());
            }
        }
        if selected.is_empty() {
            return Err("Отметь хотя бы один пункт.".into());
        }
        store.confirm_plan(self.id, &selected, time::now())?;
        Ok(selected.len())
    }
}
pub(super) fn prompt(draft: &Draft, question: &str) -> Result<String> {
    let mut targets = Vec::new();
    for (i, t) in draft.targets().enumerate() {
        targets.push(serde_json::json!({"target":i+1,"title":t.title,"block":original(t).map(interval).transpose()?}));
    }
    let message = format!(
        "Местное время: {}. Доступные цели этого сообщения: {}\n\n{}",
        time::format(time::now())?,
        serde_json::Value::Array(targets),
        question
    );
    if message.len() > 96000 {
        return Err("Слишком много задач.".into());
    }
    Ok(message)
}
