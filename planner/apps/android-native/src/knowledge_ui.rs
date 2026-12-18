use super::*;
use planner_local_store::{Entry, EntryFilter, EntryText};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Draft {
    content: EntryText,
    allowed: bool,
    revision: i64,
}

pub(super) struct Editor {
    base: Option<Entry>,
    slot: String,
    initial: Draft,
    last: Draft,
    title: GlobalRef,
    body: GlobalRef,
    goal: GlobalRef,
    rule: GlobalRef,
    allowed: GlobalRef,
    status: GlobalRef,
    timer: Instant,
    reset: Option<Draft>,
}

#[derive(Clone)]
pub(super) enum Command {
    Filter(EntryFilter, GlobalRef),
    Back,
    Reset,
    Save,
    Archive,
}

impl Editor {
    fn inputs(&self, env: &mut JNIEnv<'_>) -> Result<Draft> {
        let kind = if checked(env, &self.goal)? {
            "goal"
        } else if checked(env, &self.rule)? {
            "rule"
        } else {
            "note"
        };
        Ok(Draft {
            content: EntryText {
                kind: kind.into(),
                title: text(env, &self.title)?,
                body: text(env, &self.body)?,
            },
            allowed: checked(env, &self.allowed)?,
            revision: self.initial.revision,
        })
    }
    pub(super) fn checkpoint(
        &mut self,
        env: &mut JNIEnv<'_>,
        store: &Store,
        force: bool,
    ) -> Result<bool> {
        if !force && self.timer.elapsed() < Duration::from_millis(750) {
            return Ok(true);
        }
        self.timer = Instant::now();
        let current = self.inputs(env)?;
        if current == self.last {
            return Ok(true);
        }
        self.reset = None;
        let dirty = current != self.initial;
        let result = if dirty {
            store.put_draft(&self.slot, &serde_json::to_string(&current)?)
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
        self.last = current;
        set_text(
            env,
            self.status.as_obj(),
            if dirty {
                "Черновик на устройстве"
            } else {
                ""
            },
        )?;
        Ok(true)
    }
}

impl Ui {
    pub(super) fn notes(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
        filter: EntryFilter,
        query: &str,
    ) -> Result<()> {
        use EntryFilter::*;
        let bar = named_ref(env, a, root, "search_bar")?;
        let input = named_ref(env, a, root, "search_text")?;
        visible(env, bar.as_obj(), !query.is_empty())?;
        set_text(env, input.as_obj(), query)?;
        self.bind(
            env,
            a,
            root,
            "show_search",
            Action::Reveal(bar, input.clone()),
        )?;
        self.bind(
            env,
            a,
            root,
            "search_go",
            Action::Knowledge(Command::Filter(filter, input.clone())),
        )?;
        self.bind(
            env,
            a,
            root,
            "open_settings",
            Action::Navigate(Page::Settings),
        )?;
        for (key, mode) in [
            ("notes_all", Active),
            ("notes_ai", Allowed),
            ("notes_archive", Archive),
        ] {
            let b = view(env, a, root, key)?;
            set_bool(env, &b, "setSelected", mode == filter)?;
            self.bind(
                env,
                a,
                root,
                key,
                Action::Knowledge(Command::Filter(mode, input.clone())),
            )?;
        }
        let add_button = view(env, a, root, "add_task")?;
        let desc = env.new_string("Добавить запись")?;
        env.call_method(
            &add_button,
            "setContentDescription",
            "(Ljava/lang/CharSequence;)V",
            &[JValue::Object(&desc)],
        )?;
        let pending = store.draft("knowledge:new")?.is_some();
        let resume = view(env, a, root, "resume_note")?;
        visible(env, &resume, pending)?;
        if pending {
            self.bind(env, a, root, "resume_note", Action::Push(Page::Note(None)))?;
        }
        let entries = store.entries(filter, query)?;
        let hint = view(env, a, root, "note_hint")?;
        let info = if entries.is_empty() && !query.is_empty() {
            "Совпадений нет. Измени запрос или очисти строку поиска."
        } else if filter == Allowed {
            "Здесь только записи, которые ты отметил для ИИ. Прикрепи нужные записи кнопкой «+» в чате."
        } else if filter == Archive {
            "Архивные записи исключены из контекста. Открой запись, чтобы вернуть её."
        } else if entries.is_empty() {
            "Что важно учитывать при планировании?\n\nНажми «+», чтобы записать цель, правило или заметку. Доступ для ИИ выключен по умолчанию."
        } else {
            ""
        };
        set_text(env, &hint, info)?;
        visible(env, &hint, !info.is_empty())?;
        let col = view(env, a, root, "notes_list")?;
        let drafts = store
            .drafts()?
            .into_iter()
            .map(|(id, _)| id)
            .collect::<std::collections::HashSet<_>>();
        for note in entries {
            env.with_local_frame(48, |env| -> Result<()> {
                let row = inflate(env, a, "note_row")?;
                let mut kind = match note.content.kind.as_str() {
                    "goal" => "ЦЕЛЬ",
                    "rule" => "ПРАВИЛО",
                    _ => "ЗАМЕТКА",
                }
                .to_owned();
                if note.allowed {
                    kind.push_str("    ·    Для ИИ");
                }
                if drafts.contains(&format!("knowledge:{}", note.id)) {
                    kind.push_str("    ·    Черновик");
                }
                let label = view(env, a, &row, "note_label")?;
                set_text(env, &label, &kind)?;
                int(
                    env,
                    &label,
                    "setTextColor",
                    if note.allowed {
                        0xff047467u32
                    } else {
                        0xff536878u32
                    } as i32,
                )?;
                let button = view(env, a, &row, "note_open")?;
                button_text(env, &button, &note.content.title)?;
                let excerpt = note
                    .content
                    .body
                    .trim()
                    .chars()
                    .take(150)
                    .collect::<String>();
                dawn::field(env, a, &row, "note_excerpt", &excerpt)?;
                self.clicks.push(Click {
                    button: env.new_global_ref(&button)?,
                    action: Action::Push(Page::Note(Some(note.id))),
                });
                add(env, &col, &row)
            })?;
        }
        Ok(())
    }

    pub(super) fn note_editor(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
        id: Option<&str>,
    ) -> Result<()> {
        let slot = format!("knowledge:{}", id.unwrap_or("new"));
        let base = id.map(|key| store.entry(key)).transpose()?;
        let initial = match &base {
            Some(e) => Draft {
                content: e.content.clone(),
                allowed: e.allowed,
                revision: e.revision,
            },
            None => Draft {
                content: EntryText {
                    kind: "note".into(),
                    title: String::new(),
                    body: String::new(),
                },
                allowed: false,
                revision: 0,
            },
        };
        let mut current = initial.clone();
        let mut message = "";
        if let Some(raw) = store.draft(&slot)? {
            if let Ok(saved) = serde_json::from_str::<Draft>(&raw) {
                if saved.revision == initial.revision {
                    current = saved;
                    message = "Черновик восстановлен";
                } else {
                    message = "Запись изменилась. Открыта сохранённая версия.";
                }
            }
        }
        let get = |env: &mut JNIEnv<'_>, key| named_ref(env, a, root, key);
        let editor = Editor {
            base,
            slot,
            initial,
            last: current.clone(),
            title: get(env, "note_title")?,
            body: get(env, "note_body")?,
            goal: get(env, "goal_type")?,
            rule: get(env, "rule_type")?,
            allowed: get(env, "note_allowed")?,
            status: get(env, "note_status")?,
            timer: Instant::now(),
            reset: None,
        };
        set_text(env, editor.title.as_obj(), &current.content.title)?;
        set_text(env, editor.body.as_obj(), &current.content.body)?;
        set_text(env, editor.status.as_obj(), message)?;
        let select = match current.content.kind.as_str() {
            "rule" => "rule_type",
            "goal" => "goal_type",
            _ => "note_type",
        };
        let radio = view(env, a, root, select)?;
        set_bool(env, &radio, "setChecked", true)?;
        let archived = editor.base.as_ref().is_some_and(|e| e.archived);
        set_bool(
            env,
            editor.allowed.as_obj(),
            "setChecked",
            current.allowed && !archived,
        )?;
        let archive = view(env, a, root, "note_archive")?;
        visible(env, &archive, editor.base.is_some())?;
        if archived {
            button_text(env, &archive, "Вернуть")?;
            visible(env, editor.allowed.as_obj(), false)?;
            dawn::field(
                env,
                a,
                root,
                "note_privacy",
                "Архивная запись. После возврата разрешение для ИИ останется выключенным.",
            )?;
        }
        for (key, action) in [
            ("note_back", Command::Back),
            ("note_reset", Command::Reset),
            ("note_save", Command::Save),
            ("note_archive", Command::Archive),
        ] {
            self.bind(env, a, root, key, Action::Knowledge(action))?;
        }
        self.note = Some(editor);
        Ok(())
    }

    pub(super) fn knowledge_command(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &mut Store,
        cmd: &Command,
    ) -> Result<()> {
        if let Command::Filter(filter, input) = cmd {
            let query = text(env, input)?.trim().to_string();
            return self.show(env, a, store, Page::Notes(*filter, query));
        }
        let editor = self.note.as_mut().ok_or("Запись не открыта")?;
        match cmd {
            Command::Back => {
                if editor.checkpoint(env, store, true)? {
                    self.pop_page(env, a, store)?;
                }
            }
            Command::Reset => {
                let current = editor.inputs(env)?;
                if current != editor.initial && editor.reset.as_ref() != Some(&current) {
                    editor.reset = Some(current);
                    return set_text(
                        env,
                        editor.status.as_obj(),
                        "Нажми ещё раз, чтобы отменить изменения.",
                    );
                }
                store.discard_draft(&editor.slot)?;
                return self.pop_page(env, a, store);
            }
            Command::Save | Command::Archive => {
                let values = editor.inputs(env)?;
                let archived = editor.base.as_ref().is_some_and(|e| e.archived)
                    ^ matches!(cmd, Command::Archive);
                if let Err(e) = store.save_entry(
                    editor.base.as_ref(),
                    &values.content,
                    values.allowed,
                    archived,
                ) {
                    return set_text(env, editor.status.as_obj(), &e.to_string());
                }
                self.show(
                    env,
                    a,
                    store,
                    Page::Notes(
                        if archived {
                            EntryFilter::Archive
                        } else {
                            EntryFilter::Active
                        },
                        String::new(),
                    ),
                )?;
                self.history = Default::default();
            }
            Command::Filter(_, _) => unreachable!(),
        }
        Ok(())
    }
}
