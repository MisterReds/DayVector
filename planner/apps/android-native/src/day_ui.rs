//! The day can link back to a pending request without consuming the worker's
//! reply or revealing the prompt. Only update the text when its state changes.
use super::*;

pub(super) struct ReturnToChat {
    view: GlobalRef,
    label: Option<&'static str>,
}
impl Ui {
    pub(super) fn day_links(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
    ) -> Result<()> {
        let view = named_ref(env, a, root, "day_assignment")?;
        self.clicks.push(Click {
            button: view.clone(),
            action: Action::OpenAssignment,
        });
        self.return_to_chat = Some(ReturnToChat { view, label: None });
        self.update_chat_link(env)
    }
    pub(super) fn update_chat_link(&mut self, env: &mut JNIEnv) -> Result<()> {
        let Some(link) = self.return_to_chat.as_mut() else {
            return Ok(());
        };
        let label = self.chat.day_label();
        if label != link.label {
            if let Some(text) = label {
                button_text(env, link.view.as_obj(), text)?;
            }
            visible(env, link.view.as_obj(), label.is_some())?;
            link.label = label;
        }
        Ok(())
    }
    pub(super) fn day_focus(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
        event: planner_local_store::DayItem,
        now: i64,
        day: TimeSpan,
        count: usize,
    ) -> Result<()> {
        let label = match event.ends {
            Some(end) if event.at <= now => {
                let until = if end >= day.end_utc() {
                    time::short_date(end)?
                } else {
                    time::clock(end)?
                };
                format!("Сейчас · до {until}")
            }
            Some(_) if count <= 1 => return Ok(()),
            Some(_) => format!("Дальше · {}", time::clock(event.at)?),
            None => format!("Срок сегодня · {}", time::clock(event.at)?),
        };
        let el = view(env, a, root, "day_focus")?;
        button_text(env, &el, &format!("{label}\n{}", event.title))?;
        visible(env, &el, true)?;
        self.bind(
            env,
            a,
            root,
            "day_focus",
            Action::Push(Page::Card(Some(event.id))),
        )
    }
}
