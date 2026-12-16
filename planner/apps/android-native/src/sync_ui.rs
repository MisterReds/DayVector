use super::super::{sync_credentials::Sealed, sync_worker::Job, Result};
use super::{
    add, button_text, inflate, named_ref, new_view, set_text, text, view, Action, Click, Page, Ui,
};
use jni::{
    objects::{GlobalRef, JObject},
    JNIEnv,
};
use planner_local_store::Store;
use std::{path::PathBuf, rc::Rc};
use zeroize::Zeroizing;

pub(super) struct Controls {
    origin: GlobalRef,
    token: GlobalRef,
    ca: GlobalRef,
    status: GlobalRef,
    start: GlobalRef,
}

impl Ui {
    pub fn with_private_dir(path: PathBuf) -> Self {
        Self {
            private_dir: path,
            ..Self::default()
        }
    }

    pub(super) fn build_sync(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        self.bind(env, a, root, "sync_save", Action::SaveSync)?;
        self.bind(env, a, root, "sync_start", Action::StartSync)?;
        self.bind(
            env,
            a,
            root,
            "sync_conflicts",
            Action::Navigate(Page::Conflicts),
        )?;
        let current = Sealed::read(&self.private_dir.join("sync-connection.json"))?;
        let controls = Controls {
            origin: named_ref(env, a, root, "sync_origin")?,
            token: named_ref(env, a, root, "sync_token")?,
            ca: named_ref(env, a, root, "sync_ca")?,
            status: named_ref(env, a, root, "sync_state")?,
            start: named_ref(env, a, root, "sync_start")?,
        };
        if let Some(cfg) = current {
            set_text(env, controls.origin.as_obj(), &cfg.origin)?;
            set_text(env, controls.ca.as_obj(), &cfg.ca)?;
        }
        let hint = if let Some(halt) = store.sync_recovery_state()? {
            button_text(env, controls.start.as_obj(), "Повторить без сброса")?;
            format!(
                "{} В очереди: {}.",
                halt.hint(),
                store.queued_sync_operations()?
            )
        } else if self.sync_status.is_empty() {
            format!("В очереди: {}.", store.queued_sync_operations()?)
        } else {
            self.sync_status.clone()
        };
        set_text(env, controls.status.as_obj(), &hint)?;
        self.sync_controls = Some(controls);
        Ok(())
    }

    pub(super) fn save_sync_settings(
        &mut self,
        env: &mut JNIEnv<'_>,
        store: &mut Store,
    ) -> Result<()> {
        if self.sync_job.is_some() {
            return Ok(());
        }
        let c = self
            .sync_controls
            .as_ref()
            .ok_or("Нет экрана подключения.")?;
        let token = Zeroizing::new(text(env, &c.token)?);
        let origin = text(env, &c.origin)?;
        let ca = text(env, &c.ca)?;
        let outcome = Sealed::save(
            env,
            &self.private_dir.join("sync-connection.json"),
            &origin,
            &ca,
            token,
        )
        .and_then(|_| store.enable_sync());
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        if outcome.is_ok() {
            set_text(env, c.token.as_obj(), "")?;
        }
        self.sync_status=match outcome {
            Ok(())=>format!("Подключение сохранено. В очереди: {}.",store.queued_sync_operations()?),
            Err(_)=>"Подключение не сохранено полностью. Проверь HTTPS-адрес, токен реплики и сертификат.".into(),
        };
        set_text(env, c.status.as_obj(), &self.sync_status)
    }

    pub(super) fn sync_now(&mut self, env: &mut JNIEnv<'_>, store: &Store) -> Result<()> {
        let controls = self
            .sync_controls
            .as_ref()
            .ok_or("Нет экрана подключения.")?;
        if self.sync_job.is_some() {
            return Ok(());
        }
        if !store.sync_enabled()? {
            return set_text(
                env,
                controls.status.as_obj(),
                "Сначала сохрани подключение.",
            );
        }
        match Job::start(env, self.private_dir.clone()) {
            Ok(job) => {
                self.sync_job = Some(Rc::new(job));
                self.sync_status = "Синхронизация…".into();
            }
            Err(why) => self.sync_status = why.to_string(),
        }
        set_text(env, controls.status.as_obj(), &self.sync_status)
    }

    pub(super) fn poll_sync(
        &mut self,
        env: &mut JNIEnv<'_>,
        _a: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        if let Some(message) = self.sync_job.as_ref().and_then(|job| job.poll()) {
            self.sync_job = None;
            self.sync_status = message;
            if let Some(controls) = &self.sync_controls {
                set_text(env, controls.status.as_obj(), &self.sync_status)?;
                let start_text = if store.sync_recovery_state()?.is_some() {
                    "Повторить без сброса"
                } else {
                    "Синхронизировать"
                };
                button_text(env, controls.start.as_obj(), start_text)?;
            }
        }
        Ok(())
    }
}

impl Ui {
    pub(super) fn build_conflicts(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        self.bind(env, a, root, "conflict_back", Action::Navigate(Page::Sync))?;
        let notice = view(env, a, root, "conflict_notice")?;
        let rows = view(env, a, root, "conflict_rows")?;
        let conflict = store.sync_conflicts()?;
        let mut context = if conflict.editable.is_empty() && conflict.unsupported == 0 {
            String::from("Нет конфликтов.")
        } else {
            String::from("Задача изменилась на сервере, пока ты редактировал её локально. Сравни варианты перед выбором.")
        };
        if conflict.unsupported > 0 {
            context.push_str(&format!(
                " Операций, которые пока нельзя объединить здесь: {}. Все сохранены.",
                conflict.unsupported
            ));
        }
        if !self.conflict_notice.is_empty() {
            context.push(' ');
            context.push_str(&self.conflict_notice);
        }
        set_text(env, &notice, &context)?;
        if let Some(halt) = store.sync_recovery_state()? {
            context.push(' ');
            context.push_str(halt.hint());
            set_text(env, &notice, &context)?;
            return Ok(());
        }
        for preview in conflict.editable {
            env.with_local_frame(30,|env|->Result<()>{
                let label=new_view(env,a,"android/widget/TextView")?;
                let status=|done|if done {"выполнено"} else {"открыто"};
                let note=|note:&str|if note.is_empty() {"Нет заметки".to_owned()} else {note.to_owned()};
                set_text(env,&label,&format!(
                    "Моя карточка\n{}\n{}\nСостояние: {}\n\nС сервера · версия {}\n{}\n{}\nСостояние: {}",
                    preview.local_title,note(&preview.local_note),status(preview.local_done),preview.server_version,
                    preview.server_title,note(&preview.server_note),status(preview.server_done)))?;
                add(env,&rows,&label)?;
                for (label,choice) in [
                    ("Оставить мою правку",planner_local_store::ConflictChoice::KeepLocalEdit),
                    ("Принять с сервера",planner_local_store::ConflictChoice::TakeServer),
                ] {
                    let button=inflate(env,a,"task_row")?;
                    button_text(env,&button,label)?;
                    add(env,&rows,&button)?;
                    self.clicks.push(Click{button:env.new_global_ref(button)?,action:Action::ResolveConflict(Box::new(preview.clone()),choice)});
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub(super) fn apply_conflict(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &mut Store,
        preview: planner_local_store::ConflictPreview,
        choice: planner_local_store::ConflictChoice,
    ) -> Result<()> {
        if self.sync_job.is_some() {
            self.conflict_notice = "Дождись окончания обмена и проверь версии ещё раз.".into();
        } else {
            self.conflict_notice = match store.resolve_sync_conflict(&preview, choice) {
                Ok(()) => match choice {
                    planner_local_store::ConflictChoice::KeepLocalEdit => {
                        "Правка сохранена в новой операции. Синхронизируй, чтобы отправить её."
                    }
                    planner_local_store::ConflictChoice::TakeServer => {
                        "Версия с сервера принята. Старая команда осталась в истории."
                    }
                }
                .into(),
                Err(_) => {
                    "Карточка или очередь изменились. Решение не применено; сравни ещё раз.".into()
                }
            };
        }
        self.show(env, a, store, Page::Conflicts)
    }
}
