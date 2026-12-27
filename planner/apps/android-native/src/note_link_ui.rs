use super::{
    add, button_text, chat_ui, checked, inflate, set_bool, set_text, text, visible, Card,
    GlobalRef, JNIEnv, JObject, Result,
};
use crate::note_links::{extract, NoteLink};

const PAGE_SIZE: usize = 3;

// Only the web actions derived from the current editor text are retained.
// At most four buttons are polled, irrespective of the length of the note.
pub(super) struct Panel {
    group: GlobalRef,
    links: Vec<NoteLink>,
    buttons: Vec<GlobalRef>,
    offset: usize,
    pub(super) dirty: bool,
}
impl Panel {
    pub(super) fn new(group: GlobalRef) -> Self {
        Self {
            group,
            links: Vec::new(),
            buttons: Vec::new(),
            offset: 0,
            dirty: true,
        }
    }

    fn show_page(&mut self, env: &mut JNIEnv, a: &JObject) -> Result<()> {
        let group = self.group.as_obj();
        env.call_method(group, "removeAllViews", "()V", &[])?;
        self.buttons.clear();
        visible(env, group, !self.links.is_empty())?;
        let mut captions: Vec<_> = self
            .links
            .iter()
            .skip(self.offset)
            .take(PAGE_SIZE)
            .map(|link| link.caption.clone())
            .collect();
        if self.links.len() > PAGE_SIZE {
            let next = self.offset + PAGE_SIZE;
            captions.push(if next >= self.links.len() {
                "К первым ссылкам".to_owned()
            } else {
                format!(
                    "Ещё ссылки · {}–{} из {}",
                    next + 1,
                    (next + PAGE_SIZE).min(self.links.len()),
                    self.links.len()
                )
            });
        }
        for caption in captions {
            let button = env.with_local_frame(24, |env| -> Result<GlobalRef> {
                let button = inflate(env, a, "note_link")?;
                button_text(env, &button, &caption)?;
                add(env, group, &button)?;
                Ok(env.new_global_ref(button)?)
            })?;
            self.buttons.push(button);
        }
        Ok(())
    }

    fn update(&mut self, env: &mut JNIEnv, a: &JObject, note: &str) -> Result<()> {
        let links = extract(note);
        if links != self.links {
            self.links = links;
            self.offset = 0;
            self.show_page(env, a)?;
        }
        self.dirty = false;
        Ok(())
    }
}

impl Card {
    pub(super) fn sync_links(&mut self, env: &mut JNIEnv, a: &JObject) -> Result<()> {
        if self.links.dirty {
            let note = text(env, &self.note)?;
            self.links.update(env, a, &note)?;
        }
        Ok(())
    }
    pub(super) fn handle_link(&mut self, env: &mut JNIEnv, a: &JObject) -> Result<bool> {
        self.sync_links(env, a)?;
        for (i, button) in self.links.buttons.iter().enumerate() {
            if !checked(env, button)? {
                continue;
            }
            set_bool(env, button.as_obj(), "setChecked", false)?;
            // Taps can arrive between an IME change and the next checkpoint.
            let current = text(env, &self.note)?;
            if extract(&current) != self.links.links {
                self.links.update(env, a, &current)?;
                return Ok(true);
            }
            let idx = self.links.offset + i;
            if i >= PAGE_SIZE || idx >= self.links.links.len() {
                self.links.offset = if idx < self.links.links.len() { idx } else { 0 };
                self.links.show_page(env, a)?;
            } else if chat_ui::browse(env, a, &self.links.links[idx].url).is_err() {
                let _ = env.exception_clear();
                set_text(
                    env,
                    self.error.as_obj(),
                    "Не удалось открыть ссылку. Проверь, есть ли браузер.",
                )?;
            }
            return Ok(true);
        }
        Ok(false)
    }
}
