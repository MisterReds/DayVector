use super::super::vault_file::{Job, Output, Selection, Ticket};
use super::*;
use planner_local_store::VaultPreview;
use zeroize::Zeroizing;
#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum Mode {
    #[default]
    Home,
    Backup,
    Restore,
    Share,
    Merge,
}
impl Mode {
    fn saving(self) -> bool {
        matches!(self, Self::Backup | Self::Share)
    }
    fn heading(self) -> (&'static str, &'static str) {
        match self{
            Self::Home=>("Копии и обмен","Выбери папку на телефоне или Google Диск, если он доступен в системном окне. Файл зашифрован паролем."),
            Self::Backup=>("Создать копию","Сохраним план, заметки, напоминания, корзину, черновики и значения полей модов. Файл можно проверить через «Открыть копию» до переноса."),
            Self::Restore=>("Открыть копию","Введи пароль и выбери файл .dvault. После проверки покажем состав. Восстановление доступно только в пустой планировщик."),
            Self::Share=>("Передать изменения","Отправь на второе устройство новый зашифрованный файл задач и заметок. Корзина и напоминания включены. Черновики и поля модов остаются здесь."),
            Self::Merge=>("Принять изменения","Выбери файл .dvault со второго устройства. Покажем результат сравнения до записи. Изменённые записи базы знаний потребуют нового разрешения для ИИ."),
        }
    }
}
#[derive(Clone, Copy)]
pub(super) enum Cmd {
    Choose(Mode),
    Back,
    Cancel,
    Continue,
    Prefer(bool),
}
#[derive(Clone, Default)]
pub(super) struct Screen {
    mode: Mode,
    status: String,
    job: Option<Rc<Job>>,
    ticket: Option<Rc<Ticket>>,
    preview: Option<Arc<VaultPreview>>,
    choices: Vec<bool>,
    root: Option<GlobalRef>,
}
impl Screen {
    fn busy(&self) -> bool {
        self.job.is_some() || self.ticket.is_some()
    }
    fn finish(&mut self, s: String) {
        *self = Self {
            status: s,
            ..Self::default()
        };
    }
}
fn review(v: &VaultPreview, choices: &[bool]) -> String {
    let r = v.report();
    let date = time::format(r.created).unwrap_or_default();
    let mut text = if v.merging() {
        format!("Обмен · {date}\nНовых записей — {}\nОбновлений — {}\nИз файла в корзину — {}\nБолее свежих на телефоне — {}\nУже совпадают — {}\nРазличающихся версий — {}",r.added,r.updated,r.incoming_trash,r.kept,r.unchanged,r.conflicts.len())
    } else {
        format!("Копия от {date}\nЗадач — {} · блоков — {}\nНапоминаний — {} · в корзине — {}\nЗаметок — {} · черновиков — {}\nЗначений модов — {}\n\nМоды останутся выключенными. Доступ к заметкам для ИИ будет сброшен.",r.tasks,r.blocks,r.reminders,r.trash,r.notes,r.drafts,r.mod_values)
    };
    if !v.merging() && !r.can_restore {
        text.push_str("\n\nПроверка пройдена. Здесь уже есть данные. Для сравнения задач и заметок выбери «Принять изменения» и открой этот файл. Полную копию можно восстановить в пустой планировщик.");
    }
    if let Some(c) = r.conflicts.get(choices.len()) {
        return format!("Различие {} из {}\n\nНа телефоне\n{}\n\nВ файле\n{}\n\nВыбери запись целиком. Сохранение будет отдельным шагом.",choices.len()+1,r.conflicts.len(),c.local,c.incoming);
    }
    if !choices.is_empty() {
        text.push_str(&format!(
            "\nВыбрано из файла — {}",
            choices.iter().filter(|b| **b).count()
        ));
    }
    if !r.examples.is_empty() {
        text.push_str("\n\n");
        text.push_str(&r.examples.join("\n"));
    }
    text
}
impl Ui {
    pub(super) fn build_vault(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
    ) -> Result<()> {
        self.vault.root = Some(env.new_global_ref(root)?);
        let v = &self.vault;
        let (title, description) = v.mode.heading();
        let busy = v.busy();
        let home = v.mode == Mode::Home;
        let form = !home && !busy && v.preview.is_none();
        let preview = v.preview.as_ref();
        let conflict = preview.is_some_and(|p| v.choices.len() < p.report().conflicts.len());
        let save = v.mode.saving();
        let verify_only = preview.is_some_and(|p| !p.merging() && !p.report().can_restore);
        let label = if preview.is_some() {
            if v.mode == Mode::Merge {
                "Применить изменения"
            } else {
                "Восстановить"
            }
        } else if save {
            "Выбрать место сохранения"
        } else {
            "Выбрать файл"
        };
        for (id, s, show) in [
            ("vault_title", title, true),
            ("vault_description", description, preview.is_none() && !busy),
            ("vault_status", v.status.as_str(), !v.status.is_empty()),
            ("vault_home", "", home),
            ("vault_busy", "", busy),
            ("vault_input", "", form),
            ("vault_again", "", form && save),
            ("vault_review", "", preview.is_some()),
        ] {
            let el = view(env, a, root, id)?;
            if show && !s.is_empty() {
                set_text(env, &el, s)?;
            }
            visible(env, &el, show)?;
        }
        if let Some(p) = preview {
            let el = view(env, a, root, "vault_review")?;
            set_text(env, &el, &review(p, &v.choices))?;
        }
        for (id, show, cmd) in [
            ("vault_back", !busy, Cmd::Back),
            ("vault_backup", home, Cmd::Choose(Mode::Backup)),
            ("vault_restore", home, Cmd::Choose(Mode::Restore)),
            ("vault_share", home, Cmd::Choose(Mode::Share)),
            ("vault_merge", home, Cmd::Choose(Mode::Merge)),
            ("vault_local", conflict, Cmd::Prefer(false)),
            ("vault_incoming", conflict, Cmd::Prefer(true)),
            (
                "vault_continue",
                form || preview.is_some() && !conflict && !verify_only,
                Cmd::Continue,
            ),
            ("vault_cancel", preview.is_some(), Cmd::Cancel),
        ] {
            let el = view(env, a, root, id)?;
            visible(env, &el, show)?;
            if show {
                if id == "vault_continue" {
                    button_text(env, &el, label)?;
                }
                if id == "vault_cancel" && verify_only {
                    button_text(env, &el, "Закрыть")?;
                }
                self.bind(env, a, root, id, Action::Vault(cmd))?;
            }
        }
        Ok(())
    }
    pub(super) fn vault_cmd(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
        cmd: Cmd,
    ) -> Result<()> {
        let v = &mut self.vault;
        if v.busy() {
            return Ok(());
        }
        let path = self.private_dir.join("planner.sqlite3");
        match cmd {
            Cmd::Choose(mode) => {
                v.mode = mode;
                v.status.clear();
            }
            Cmd::Back if v.mode == Mode::Home => return self.pop_page(env, a, store),
            Cmd::Back if !v.choices.is_empty() => {
                v.choices.pop();
            }
            Cmd::Back | Cmd::Cancel => {
                v.finish(String::new());
            }
            Cmd::Prefer(remote) => v.choices.push(remote),
            Cmd::Continue if v.preview.is_some() => {
                let Some(p) = v.preview.take() else {
                    return Ok(());
                };
                let choices = std::mem::take(&mut v.choices);
                v.status = "Записываю подтверждённые изменения…".into();
                v.job = Some(Job::start(false, move || {
                    let mut db = Store::open(&path)?;
                    db.apply_vault(&p, &choices)?;
                    let r = p.report();
                    let note = if p.merging() {
                        format!("Обмен завершён. Новых записей — {}, обновлений — {}. Для обратного обмена создай файл на этом устройстве.",r.added,r.updated+choices.iter().filter(|n|**n).count())
                    } else {
                        format!("Восстановлено задач — {}, заметок — {}. Проверь уведомления в настройках.",r.tasks,r.notes)
                    };
                    Ok(Output::Done(note))
                })?);
            }
            Cmd::Continue => {
                let root = v.root.as_ref().ok_or("vault")?.as_obj();
                let key = named_ref(env, a, root, "vault_password")?;
                let again = named_ref(env, a, root, "vault_again")?;
                let pass = Zeroizing::new(text(env, &key)?);
                let problem = if pass.trim().chars().count() < 12 {
                    Some("Нужно не менее 12 символов.")
                } else if v.mode.saving() && Zeroizing::new(text(env, &again)?) != pass {
                    Some("Пароли не совпали. Повтори пароль.")
                } else {
                    None
                };
                if let Some(message) = problem {
                    let hint = view(env, a, root, "vault_error")?;
                    return set_text(env, &hint, message);
                }
                set_text(env, key.as_obj(), "")?;
                set_text(env, again.as_obj(), "")?;
                dawn::hide_keyboard(env, a)?;
                if v.mode.saving() {
                    let backup = v.mode == Mode::Backup;
                    v.status = "Защищаю данные на устройстве…".into();
                    v.job = Some(Job::start(false, move || {
                        let mut db = Store::open(&path)?;
                        Ok(Output::Choose(Arc::new(db.export_vault(
                            &pass,
                            time::now(),
                            backup,
                        )?)))
                    })?);
                } else {
                    match Ticket::choose(
                        env,
                        a,
                        Selection::Read(pass, v.mode == Mode::Merge),
                        path,
                        false,
                    ) {
                        Ok(t) => {
                            v.ticket = Some(t);
                            v.status = "Выбери файл .dvault".into();
                        }
                        Err(_) => {
                            let _ = env.exception_clear();
                            v.finish("Не удалось открыть выбор файлов.".into());
                        }
                    }
                }
            }
        }
        self.show(env, a, store, Page::Vault)
    }
    pub(super) fn poll_vault(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
    ) -> Result<()> {
        if self.page != Page::Vault {
            return Ok(());
        }
        let v = &mut self.vault;
        if let Some(result) = v.ticket.as_ref().and_then(|ticket| ticket.take()) {
            v.ticket = None;
            match result {
                Ok(job) => {
                    v.job = Some(job);
                    v.status = if v.mode.saving() {
                        "Записываю и проверяю файл…"
                    } else {
                        "Проверяю пароль и содержимое… "
                    }
                    .into();
                }
                Err(e) => {
                    let s = e.to_string();
                    v.finish(if s.starts_with(|c: char| matches!(c, 'А'..='Я')) {
                        s
                    } else {
                        "Файл недоступен. Повтори выбор.".into()
                    });
                }
            }
        } else if let Some(result) = v.job.as_ref().and_then(|j| j.poll()) {
            v.job = None;
            match result {
                Err(e) => v.finish(e),
                Ok(Output::Done(text)) => v.finish(text),
                Ok(Output::Preview(plan)) => {
                    v.status.clear();
                    v.preview = Some(plan);
                }
                Ok(Output::Choose(data)) => {
                    let path = self.private_dir.join("planner.sqlite3");
                    match Ticket::choose(
                        env,
                        a,
                        Selection::Write(data),
                        path,
                        v.mode == Mode::Backup,
                    ) {
                        Ok(t) => {
                            v.ticket = Some(t);
                            v.status = "Выбери место для файла".into();
                        }
                        Err(_) => {
                            let _ = env.exception_clear();
                            v.finish("Не удалось открыть выбор папки.".into());
                        }
                    }
                }
            }
        } else {
            return Ok(());
        }
        self.show(env, a, store, Page::Vault)
    }
}
