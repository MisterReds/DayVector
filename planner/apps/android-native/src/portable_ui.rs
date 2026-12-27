use super::super::{portable_file, Result};
use super::{button_text, set_text, view, visible, Action, Page, Ui};
use jni::{objects::JObject, JNIEnv};
use planner_local_store::{PortableImport, Store};
use std::rc::Rc;

#[derive(Clone, Default)]
pub(super) struct Transfer {
    read: Option<Rc<portable_file::Import>>,
    save: Option<Rc<portable_file::Export>>,
    last: Option<portable_file::Saved>,
    preview: Option<Rc<PortableImport>>,
    ask_export: bool,
    status: String,
}

#[derive(Clone, Copy)]
pub(super) enum TransferAction {
    PreviewExport,
    CheckSaved,
    Export,
    Restore,
    Cancel,
}

fn sample_titles(preview: &PortableImport) -> String {
    preview
        .titles()
        .take(5)
        .map(|title| {
            let mut chars = title.chars();
            let mut item: String = chars
                .by_ref()
                .take(80)
                .map(|c| {
                    if c.is_control()
                        || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    {
                        '�'
                    } else {
                        c
                    }
                })
                .collect();
            if chars.next().is_some() {
                item.push('…');
            }
            format!("• {item}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Ui {
    pub fn receive_transfer(&mut self, input: std::result::Result<portable_file::Import, String>) {
        let last = self.transfer.last.take();
        self.transfer = match input {
            Ok(reader) => Transfer {
                read: Some(Rc::new(reader)),
                status: "Открываю выбранный файл…".into(),
                ..Transfer::default()
            },
            Err(message) => Transfer {
                status: message,
                ..Transfer::default()
            },
        };
        self.transfer.last = last;
    }

    pub fn close_transfer(&self, env: &mut JNIEnv<'_>) {
        if let Some(reader) = self.transfer.read.as_ref() {
            reader.cancel(env);
        }
    }

    pub(super) fn clear_transfer_preview(&mut self, env: &mut JNIEnv<'_>) {
        let had_input = self.transfer.read.is_some() || self.transfer.preview.is_some();
        self.close_transfer(env);
        self.transfer.read = None;
        self.transfer.preview = None;
        self.transfer.ask_export = false;
        if had_input && self.transfer.save.is_none() {
            self.transfer.status = "Просмотр закрыт. Задачи не изменились.".into();
        }
    }

    pub(super) fn build_transfer(
        &mut self,
        env: &mut JNIEnv<'_>,
        activity: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        let api_supported = portable_file::export_supported(env)?;
        let idle = self.transfer.read.is_none()
            && self.transfer.save.is_none()
            && self.transfer.preview.is_none()
            && !self.transfer.ask_export;
        let intro = view(env, activity, root, "transfer_intro")?;
        visible(env, &intro, idle)?;
        for (id, format) in [
            ("transfer_json", portable_file::Format::Snapshot),
            ("transfer_txt", portable_file::Format::Text),
        ] {
            let btn = view(env, activity, root, id)?;
            visible(env, &btn, idle)?;
            if idle {
                self.bind(
                    env,
                    activity,
                    root,
                    id,
                    Action::ChooseLocal(super::local_pick_ui::Kind::Data(format)),
                )?;
            }
        }
        let ready = self.transfer.preview.is_some()
            && self.sync_job.is_none()
            && matches!(
                self.private_dir.join("sync-connection.json").try_exists(),
                Ok(false)
            )
            && store.can_restore_portable().unwrap_or(false);
        let notice = if let Some(preview) = &self.transfer.preview {
            let counts = preview.counts();
            let mut message=format!("Копия DayVector · JSON\nЗадач {} · подзадач {}\nСроков {} · блоков {}\nПунктов чек-листов {}\nСохранённых значений модов {}\nЗаписей базы знаний {}\n\nПосле восстановления доступ к записям для ИИ и моды будут выключены. Подключение к серверу не переносится.",counts.tasks,counts.children,counts.deadlines,counts.blocks,counts.checklist,counts.mod_values,counts.knowledge);
            message.push_str("\n\n");
            message.push_str(&sample_titles(preview));
            message.push_str(if ready {"\n\nДанные будут добавлены в пустой планировщик."}else{"\n\nПроверка пройдена. Для восстановления нужна пустая база без подключения к серверу."});
            message
        } else if self.transfer.ask_export {
            "Сохранить незашифрованную копию задач и всех записей базы знаний, включая архив, в общую папку «Загрузки / DayVector»? Токены и настройки синхронизации не попадут в файл. Храни его в безопасном месте.".into()
        } else if self.transfer.status.is_empty() && !api_supported {
            "На Android 9 доступен только импорт. Для сохранения копии нужен Android 10 или новее."
                .into()
        } else {
            self.transfer.status.clone()
        };
        let status = view(env, activity, root, "transfer_status")?;
        set_text(env, &status, &notice)?;
        visible(env, &status, !notice.is_empty())?;

        for (id, show, action) in [
            (
                "transfer_check",
                idle && self.transfer.last.is_some(),
                TransferAction::CheckSaved,
            ),
            (
                "transfer_export_preview",
                idle && api_supported,
                TransferAction::PreviewExport,
            ),
            (
                "transfer_export_confirm",
                self.transfer.ask_export,
                TransferAction::Export,
            ),
            ("transfer_restore", ready, TransferAction::Restore),
            (
                "transfer_cancel",
                self.transfer.ask_export
                    || self.transfer.preview.is_some()
                    || self.transfer.read.is_some(),
                TransferAction::Cancel,
            ),
        ] {
            let button = view(env, activity, root, id)?;
            visible(env, &button, show)?;
            if id == "transfer_cancel" && self.transfer.preview.is_some() && !ready {
                button_text(env, &button, "Закрыть")?;
            }
            if show {
                self.bind(env, activity, root, id, Action::Transfer(action))?;
            }
        }
        Ok(())
    }

    pub(super) fn transfer_action(
        &mut self,
        env: &mut JNIEnv<'_>,
        activity: &JObject<'_>,
        store: &mut Store,
        action: TransferAction,
    ) -> Result<()> {
        match action {
            TransferAction::CheckSaved => {
                if let Some(last) = &self.transfer.last {
                    match portable_file::Import::from_uri(
                        env,
                        activity,
                        last.uri.as_obj(),
                        portable_file::Format::Snapshot,
                    ) {
                        Ok(file) => self.receive_transfer(Ok(file)),
                        Err(_) => {
                            let _ = env.exception_clear();
                            self.transfer.status="Не удалось снова открыть файл. Проверь папку «Загрузки / DayVector».".into();
                        }
                    }
                }
            }
            TransferAction::PreviewExport => {
                self.transfer.ask_export = true;
            }
            TransferAction::Export if self.transfer.ask_export => {
                self.transfer.ask_export = false;
                self.transfer.last = None;
                self.transfer.status = match portable_file::Export::begin(
                    env,
                    activity,
                    self.private_dir.join("planner.sqlite3"),
                ) {
                    Ok(save) => {
                        self.transfer.save = Some(Rc::new(save));
                        "Сохраняю локальную копию…".into()
                    }
                    Err(_) => {
                        if env.exception_check().unwrap_or(false) {
                            let _ = env.exception_clear();
                        }
                        "Копия не сохранена. Проверь Android и дождись предыдущей операции.".into()
                    }
                };
            }
            TransferAction::Restore => {
                if let Some(preview) = self.transfer.preview.take() {
                    // A previously saved connection config can survive a failed
                    // activation; do not restore into that existing sync setup.
                    self.transfer.status = if self.sync_job.is_some()
                        || !matches!(
                            self.private_dir.join("sync-connection.json").try_exists(),
                            Ok(false)
                        ) {
                        "Импорт доступен только в пустой планировщик без подключения к серверу."
                            .into()
                    } else {
                        match store.import_portable(&preview) {
                            Ok(done) => format!(
                                "Восстановлено задач: {} (подзадач: {}). Блоков: {}. Пунктов чек-листа: {}. Значений модов: {}. Записей базы знаний: {}. Синхронизация не запускалась.",
                                done.tasks, done.children, done.blocks, done.checklist, done.mod_values, done.knowledge,
                            ),
                            Err(_) => "Импорт не выполнен. Для восстановления нужна пустая локальная база без синхронизации. Данные не изменились.".into(),
                        }
                    };
                }
            }
            TransferAction::Cancel => {
                let checked = self.transfer.preview.is_some();
                self.clear_transfer_preview(env);
                self.transfer.status = if checked {
                    "Просмотр закрыт. Данные не изменились."
                } else {
                    "Операция отменена. Данные не изменились."
                }
                .into();
            }
            _ => return Ok(()),
        }
        self.show(env, activity, store, Page::Transfer)
    }

    pub(super) fn poll_transfer(
        &mut self,
        env: &mut JNIEnv<'_>,
        activity: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        if let Some(outcome) = self.transfer.save.as_ref().and_then(|job| job.poll()) {
            self.transfer.save = None;
            self.transfer.status = match outcome {
                Ok(saved) => {
                    let message = format!("Сохранено в Загрузки / DayVector\n{}", saved.name);
                    self.transfer.last = Some(saved);
                    message
                }
                Err(why) => why.into(),
            };
            if self.page == Page::Transfer {
                self.show(env, activity, store, Page::Transfer)?;
            }
        }
        if let Some(outcome) = self.transfer.read.as_ref().and_then(|job| job.poll(env)) {
            self.transfer.read = None;
            if self.page == Page::Transfer {
                match outcome {
                    Ok((portable_file::Format::Text, parsed)) => {
                        self.transfer.status.clear();
                        return self.transfer_list(env, activity, store, parsed);
                    }
                    Ok((portable_file::Format::Snapshot, parsed)) => {
                        self.transfer.status.clear();
                        self.transfer.preview = Some(Rc::new(parsed));
                    }
                    Err(why) => self.transfer.status = why.into(),
                }
                self.show(env, activity, store, Page::Transfer)?;
            }
        }
        Ok(())
    }
}
