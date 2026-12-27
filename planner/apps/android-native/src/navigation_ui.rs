//! UI navigation stores small positions, never views, documents or draft contents.
//! Scroll restoration must run after setContentView and the first layout pass.
use super::*;

#[derive(Clone, Default)]
pub(super) struct Position {
    pub(super) offset: usize,
    pub(super) scroll: i32,
    pub(super) receipt: Option<i64>,
}

impl Ui {
    pub(super) fn position(&self, env: &mut JNIEnv) -> Result<Position> {
        let scroll = if let Some(view) = &self.page_scroll {
            env.call_method(view.as_obj(), "getScrollY", "()I", &[])?
                .i()?
        } else {
            0
        };
        Ok(Position {
            offset: self.list_offset,
            scroll,
            receipt: (self.page == Page::Import)
                .then(|| self.import.selected_id())
                .flatten(),
        })
    }

    pub(super) fn restore_scroll(&mut self, env: &mut JNIEnv) -> Result<()> {
        if self.restore_y > 0 {
            if let Some(view) = &self.page_scroll {
                if env
                    .call_method(view.as_obj(), "isLaidOut", "()Z", &[])?
                    .z()?
                {
                    env.call_method(
                        view.as_obj(),
                        "scrollTo",
                        "(II)V",
                        &[JValue::Int(0), JValue::Int(self.restore_y)],
                    )?;
                    self.restore_y = 0;
                }
            }
        }
        Ok(())
    }

    pub(in crate::android) fn system_back(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &mut Store,
    ) -> Result<()> {
        if self.camera.is_some() {
            return self.show(env, a, store, Page::Chat);
        }
        if let Some(card) = self.card.as_mut() {
            if !card.checkpoint(env, store, true)? {
                return Ok(());
            }
        }
        match self.page {
            Page::Chat => return self.chat_command(env, a, store, chat_ui::Command::Back),
            Page::Import => return self.import_command(env, a, store, import_ui::Cmd::Back),
            Page::Vault => return self.vault_cmd(env, a, store, vault_ui::Cmd::Back),
            Page::Note(_) => {
                return self.knowledge_command(env, a, store, &knowledge_ui::Command::Back)
            }
            Page::Transfer => self.clear_transfer_preview(env),
            _ => {}
        }
        if !self.history.is_empty() {
            return self.pop_page(env, a, store);
        }
        let to = match &self.page {
            Page::Today | Page::Inbox if self.start_page() == self.page => {
                let moved = env
                    .call_method(a, "moveTaskToBack", "(Z)Z", &[JValue::Bool(0)])?
                    .z()?;
                if !moved {
                    env.call_method(a, "finish", "()V", &[])?;
                }
                return Ok(());
            }
            Page::Day(_) => Page::Today,
            Page::Month(d) => Page::Week(*d),
            Page::Filtered(..)
            | Page::Search(_)
            | Page::Overdue
            | Page::Archive
            | Page::Categories
            | Page::Children(_)
            | Page::Deadlines(_)
            | Page::Imported(_) => Page::Inbox,
            Page::Conflicts => Page::Sync,
            Page::Drafts | Page::Trash | Page::Mods | Page::Sync | Page::Transfer => Page::Settings,
            _ => self.start_page(),
        };
        self.show(env, a, store, to)
    }
}
