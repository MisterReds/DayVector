//! A typed proposal is saved inside the account-bound sealed history. Only
//! already-resolved targets are retained. No draft, files or response markup.
//! The planner DB is authoritative for acceptance, rejection and undo.
use planner_domain::{PlanChange, PlanTarget, TimeBlock, TimeSpan, Title};
use planner_local_store::PlanDecision;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

type Slot = (i64, i64);
fn slot(s: TimeSpan) -> Slot {
    (s.start_utc(), s.end_utc())
}
fn span((a, b): Slot) -> Option<TimeSpan> {
    TimeSpan::new(a, b).ok()
}
#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    task: String,
    title: String,
    deadline: Option<i64>,
    key: Option<String>,
    blocks: Vec<(String, Slot)>,
}
impl Snapshot {
    fn new(t: &PlanTarget) -> Self {
        Self {
            task: t.task_id.clone(),
            title: t.title.clone(),
            deadline: t.deadline_utc,
            key: t.block_id.clone(),
            blocks: t
                .blocks
                .iter()
                .map(|b| (b.id.clone(), slot(b.span)))
                .collect(),
        }
    }
    fn target(&self) -> Option<PlanTarget> {
        if self.task.is_empty()
            || self.key.is_none() != self.blocks.is_empty()
            || self
                .key
                .as_ref()
                .is_some_and(|key| !self.blocks.iter().any(|(k, _)| k == key))
        {
            return None;
        }
        let blocks = self
            .blocks
            .iter()
            .map(|(id, t)| {
                Some(TimeBlock {
                    id: id.clone(),
                    task_id: self.task.clone(),
                    span: span(*t)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(PlanTarget {
            task_id: self.task.clone(),
            title: self.title.clone(),
            deadline_utc: self.deadline,
            block_id: self.key.clone(),
            blocks: blocks.into(),
        })
    }
}
// Keep both older variants readable in existing sealed chats.
#[derive(Clone, Serialize, Deserialize)]
enum Step {
    Create(String, Option<Slot>, #[serde(default)] Option<i64>),
    Schedule {
        #[serde(flatten)]
        snapshot: Snapshot,
        to: Slot,
    },
    Deadline(Snapshot, i64),
    Complete(Snapshot),
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Memo {
    key: [u8; 16],
    steps: Vec<Step>,
    #[serde(skip)]
    pub decision: Option<PlanDecision>,
    #[serde(default)]
    pub continue_after: bool,
}
impl Memo {
    pub fn capture(changes: &[PlanChange]) -> Option<Self> {
        if !(1..=16).contains(&changes.len()) {
            return None;
        }
        let steps = changes
            .iter()
            .map(|change| match change {
                PlanChange::Create {
                    title,
                    span,
                    deadline_utc,
                } => Step::Create(title.clone(), span.map(slot), *deadline_utc),
                PlanChange::Schedule { target, span } => Step::Schedule {
                    snapshot: Snapshot::new(target),
                    to: slot(*span),
                },
                PlanChange::Deadline { target, at } => Step::Deadline(Snapshot::new(target), *at),
                PlanChange::Complete { target } => Step::Complete(Snapshot::new(target)),
            })
            .collect();
        Some(Self {
            key: *Uuid::new_v4().as_bytes(),
            steps,
            decision: Some(PlanDecision::Pending),
            continue_after: false,
        })
    }
    pub fn id(&self) -> Uuid {
        Uuid::from_bytes(self.key)
    }
    pub fn changes(&self) -> Option<Vec<PlanChange>> {
        if self.id().is_nil() || !(1..=16).contains(&self.steps.len()) {
            return None;
        }
        self.steps
            .iter()
            .map(|step| {
                Some(match step {
                    Step::Create(title, at, deadline) => {
                        Title::parse(title).ok()?;
                        PlanChange::Create {
                            title: title.clone(),
                            deadline_utc: *deadline,
                            span: match *at {
                                Some(t) => Some(span(t)?),
                                None => None,
                            },
                        }
                    }
                    Step::Schedule { snapshot, to } => PlanChange::Schedule {
                        target: snapshot.target()?,
                        span: span(*to)?,
                    },
                    Step::Deadline(snapshot, at) => PlanChange::Deadline {
                        target: snapshot.target()?,
                        at: *at,
                    },
                    Step::Complete(snapshot) => PlanChange::Complete {
                        target: snapshot.target()?,
                    },
                })
            })
            .collect()
    }
    fn lines(mask: u16) -> String {
        (0..16)
            .filter(|&i| mask & (1 << i) != 0)
            .map(|i| (i + 1).to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
    pub fn status(&self) -> String {
        use PlanDecision::*;
        match self.decision {
            Some(Accepted(mask)) => {
                format!("Сохранено {} из {}", mask.count_ones(), self.steps.len())
            }
            Some(Reverted(mask)) => format!("Отменено изменений · {}", mask.count_ones()),
            Some(Rejected) => "План отклонён".into(),
            Some(Pending) => format!("Проверить план · {}", self.steps.len()),
            _ => "Проверка плана недоступна".into(),
        }
    }
    /// Never feed raw operation data, selected files, IDs, titles, or private
    /// timestamps back to the model in later turns.
    pub fn context(&self) -> String {
        use PlanDecision::*;
        let msg = match self.decision {
            Some(Accepted(mask)) => format!(
                "Сохранены пункты {}. Остальные не применялись.",
                Self::lines(mask)
            ),
            Some(Reverted(mask)) => format!(
                "Пункты {} были применены и затем отменены на этом устройстве.",
                Self::lines(mask)
            ),
            Some(Rejected) => "Пользователь отклонил предложение. Изменений нет.".into(),
            Some(Pending) => "Нет подтверждения. План не применён.".into(),
            _ => "Состояние недоступно.".into(),
        };
        format!(
            "Решение в DayVector по плану из {} пунктов. {msg}",
            self.steps.len()
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{context, restore, snapshot_plan};
    use planner_local_store::Store;
    #[test]
    fn sealed_record_round_trip_restores_a_target_but_never_forwards_it() {
        let t = TimeSpan::new(900, 1800).unwrap();
        let target = PlanTarget {
            task_id: "private-ID".into(),
            title: "Секрет".into(),
            deadline_utc: Some(3600),
            blocks: vec![TimeBlock {
                id: "old".into(),
                task_id: "private-ID".into(),
                span: t,
            }]
            .into(),
            block_id: Some("old".into()),
        };
        let changes = [
            PlanChange::Create {
                title: "private-new".into(),
                deadline_utc: None,
                span: None,
            },
            PlanChange::Schedule {
                target,
                span: TimeSpan::new(1020, 1920).unwrap(),
            },
        ];
        let memo = Memo::capture(&changes).unwrap();
        assert_eq!(memo.status(), "Проверить план · 2");
        let bytes = snapshot_plan(
            "owner",
            &[],
            "вопрос",
            "файл",
            "текст <dayvector>[]</dayvector>",
            Some(memo.clone()),
        )
        .unwrap();
        let data = std::str::from_utf8(&bytes).unwrap();
        assert!(restore("other", data).is_none());
        let mut turns = restore("owner", data).unwrap();
        let p = turns[0].plan.as_ref().unwrap();
        assert_eq!(p.id(), memo.id());
        assert!(p.decision.is_none());
        assert_eq!(p.changes().unwrap(), changes);
        for (decision, word) in [
            (PlanDecision::Accepted(2), "Сохранены пункты 2."),
            (PlanDecision::Rejected, "отклонил"),
            (PlanDecision::Reverted(2), "отменены"),
        ] {
            turns[0].plan.as_mut().unwrap().decision = Some(decision);
            let prompt = context(&turns);
            let text = &prompt[0].1;
            assert!(text.contains(word));
            for s in ["private", "old", "Секрет", "900", "<dayvector>", "файл"] {
                assert!(!text.contains(s))
            }
        }
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        db.confirm_selected(memo.id(), &memo.changes().unwrap(), 1, 0)
            .unwrap();
        assert_eq!(
            db.plan_decision(memo.id()).unwrap(),
            PlanDecision::Accepted(1)
        );
        db.undo_plan(memo.id(), 1).unwrap();
        assert_eq!(
            db.plan_decision(memo.id()).unwrap(),
            PlanDecision::Reverted(1)
        );
    }
}
