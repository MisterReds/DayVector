use super::{super::sync_credentials::Sealed, *};
use crate::chat::{self, Pending, Profile};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Mutex,
    },
};
use zeroize::Zeroizing;
static ACCESS: Mutex<()> = Mutex::new(());
const STORAGE: &str = "Не удалось открыть сессию в Android Keystore.";
type R<T> = std::result::Result<T, &'static str>;
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Command {
    Login,
    Cancel,
    Logout,
    Model,
    Clear,
    Day,
    Notes,
    Send,
    Usage,
    Back,
}
enum Outcome {
    Models(Vec<(String, String)>),
    Answer(String),
    Logout(bool),
}
struct Job {
    rx: Receiver<R<Outcome>>,
    cancel: Arc<AtomicBool>,
    command: Command,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
#[derive(Default, Clone)]
pub(super) struct Assistant {
    job: Option<Rc<Job>>,
    history: Vec<(String, String)>,
    draft: String,
    status: String,
    models: Vec<(String, String)>,
    index: usize,
    active: bool,
    loaded: bool,
}
fn save(env: &mut JNIEnv, path: &Path, p: &Profile) -> R<()> {
    let data = Zeroizing::new(serde_json::to_vec(p).map_err(|_| STORAGE)?);
    Sealed::save_chat(env, path, &data).map_err(|_| STORAGE)
}
fn load(env: &mut JNIEnv, path: &Path) -> R<Profile> {
    match Sealed::read_chat(env, path).map_err(|_| STORAGE)? {
        Some(data) => serde_json::from_str(&data).map_err(|_| STORAGE),
        None => Ok(Profile::default()),
    }
}
fn browse(env: &mut JNIEnv, a: &JObject, url: &str) -> Result<()> {
    let url = env.new_string(url)?;
    let uri = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&url)],
        )?
        .l()?;
    let action = env.new_string("android.intent.action.VIEW")?;
    let intent = env.new_object(
        "android/content/Intent",
        "(Ljava/lang/String;Landroid/net/Uri;)V",
        &[JValue::Object(&action), JValue::Object(&uri)],
    )?;
    env.call_method(
        a,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&intent)],
    )?;
    Ok(())
}
impl Assistant {
    fn start(&mut self, env: &mut JNIEnv, a: &JObject, path: PathBuf, cmd: Command) -> R<()> {
        let _lock = ACCESS
            .try_lock()
            .map_err(|_| "Дождись завершения предыдущего запроса.")?;
        let mut profile = load(env, &path)?;
        let mut pending = None;
        if cmd == Command::Login {
            if profile.host.is_empty() {
                profile.host = uuid::Uuid::new_v4().urn().to_string();
                save(env, &path, &profile)?;
            }
            let (listener, url) = Pending::start(&profile)?;
            browse(env, a, url.as_str()).map_err(|_| "Для входа нужен установленный браузер.")?;
            pending = Some(listener);
        }
        let vm = env.get_java_vm().map_err(|_| STORAGE)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let model = self.models.get(self.index).map(|m| m.0.clone());
        let history = self.history.clone();
        let question = self.draft.clone();
        let (tx, rx) = mpsc::channel();
        drop(_lock);
        std::thread::Builder::new()
            .name("dayvector-chat".into())
            .spawn(move || {
                let result = (|| -> R<Outcome> {
                    let _guard = ACCESS
                        .try_lock()
                        .map_err(|_| "Другой запрос ещё выполняется.")?;
                    let mut env = vm.attach_current_thread().map_err(|_| STORAGE)?;
                    if cmd == Command::Logout {
                        let revoked = chat::http().and_then(|http| profile.revoke(&http)).is_ok();
                        profile.clear();
                        save(&mut env, &path, &profile)?;
                        return Ok(Outcome::Logout(revoked));
                    }
                    let http = chat::http()?;
                    if let Some(p) = pending {
                        p.finish(&http, &mut profile, &stop)?;
                        if stop.load(Ordering::Acquire) {
                            let _ = profile.revoke(&http);
                            return Err("Вход отменён.");
                        }
                        save(&mut env, &path, &profile)?;
                    } else if profile.refresh(&http)? {
                        save(&mut env, &path, &profile)?;
                    }
                    if cmd == Command::Send {
                        return Ok(Outcome::Answer(profile.ask(
                            &http,
                            &model.ok_or("Выбери модель.")?,
                            &history,
                            &question,
                        )?));
                    }
                    Ok(Outcome::Models(profile.models(&http)?))
                })();
                let _ = tx.send(result);
            })
            .map_err(|_| "Не удалось запустить запрос.")?;
        self.job = Some(Rc::new(Job {
            rx,
            cancel,
            command: cmd,
        }));
        self.status = match cmd {
            Command::Login => "Подтверди вход в браузере и вернись сюда.",
            Command::Send => "ChatGPT готовит ответ…",
            Command::Logout => "Завершаю сеанс…",
            _ => "Загружаю модели…",
        }
        .into();
        Ok(())
    }
}
fn attachment(store: &Store, cmd: Command) -> Result<String> {
    let mut parts = Vec::new();
    if cmd == Command::Day {
        let now = time::now();
        let hidden = store.hidden_tasks()?;
        let tasks = store.tasks()?;
        for block in store.blocks_between(time::day(now)?)? {
            if hidden.contains(&block.task_id) {
                continue;
            }
            if let Some(t) = tasks.iter().find(|t| t.id == block.task_id) {
                parts.push(format!(
                    "{}–{} {}{}",
                    time::clock(block.span.start_utc())?,
                    time::clock(block.span.end_utc())?,
                    if t.done { "✓ " } else { "" },
                    t.title
                ));
            }
        }
        if !parts.is_empty() {
            parts.insert(0, format!("План на сегодня · {}", time::day_label(now)?));
        }
    } else {
        for n in store.entries(EntryFilter::Allowed, "")? {
            if n.allowed && !n.archived {
                parts.push(format!("Заметка «{}»\n{}", n.content.title, n.content.body));
                if parts.last().unwrap().len() > 48000 {
                    break;
                }
            }
        }
    }
    Ok(parts.join("\n"))
}
impl Ui {
    pub(super) fn build_chat(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
    ) -> Result<()> {
        use Command::*;
        for (id, c) in [
            ("chat_login", Login),
            ("chat_model", Model),
            ("chat_back", Back),
            ("chat_notes", Notes),
            ("chat_day", Day),
            ("chat_clear", Clear),
            ("chat_send", Send),
            ("chat_cancel", Cancel),
            ("chat_logout", Logout),
            ("chat_usage", Usage),
        ] {
            self.bind(env, a, root, id, Action::Chat(c))?;
        }
        let s = &mut self.chat;
        if !s.loaded && s.job.is_none() {
            match load(env, &self.private_dir.join("assistant.sealed")) {
                Ok(profile) => {
                    s.active = profile.active();
                    s.loaded = true;
                }
                Err(msg) => {
                    let _ = env.exception_clear();
                    s.status = msg.into();
                }
            }
        }
        let busy = s.job.is_some();
        let ready = s.active && !s.models.is_empty();
        let login = s.job.as_ref().is_some_and(|j| j.command == Login);
        for (id, show) in [
            ("chat_cancel", login),
            ("chat_hint", s.history.is_empty()),
            ("chat_history", !s.history.is_empty()),
            ("chat_intro", !busy && !s.active),
            ("chat_usage", s.active),
            ("chat_logout", s.active && !busy),
            ("chat_model", ready && !busy),
            (
                "chat_clear",
                !busy && (!s.history.is_empty() || !s.draft.is_empty()),
            ),
        ] {
            let v = view(env, a, root, id)?;
            visible(env, &v, show)?;
        }
        let send = view(env, a, root, "chat_send")?;
        if !s.active {
            visible(env, &send, false)?;
        } else if !ready && !busy {
            button_text(env, &send, "Загрузить модели")?;
        }
        let model = view(env, a, root, "chat_model")?;
        button_text(
            env,
            &model,
            &s.models
                .get(s.index)
                .map(|m| format!("{} · сменить", m.1))
                .unwrap_or_else(|| "Загрузить модели".into()),
        )?;
        let status = view(env, a, root, "chat_status")?;
        visible(env, &status, !s.status.is_empty())?;
        set_text(env, &status, &s.status)?;
        let history = view(env, a, root, "chat_history")?;
        let conversation = s
            .history
            .iter()
            .rev()
            .map(|(q, r)| format!("ChatGPT\n{r}\n\nВы\n{q}"))
            .collect::<Vec<_>>()
            .join("\n\n— — —\n\n");
        set_text(env, &history, &conversation)?;
        let draft = named_ref(env, a, root, "chat_draft")?;
        set_text(env, draft.as_obj(), &s.draft)?;
        int(
            env,
            draft.as_obj(),
            "setSelection",
            s.draft.encode_utf16().count() as i32,
        )?;
        self.composer = Some(draft);
        for id in ["chat_draft", "chat_day", "chat_notes", "chat_send"] {
            let v = view(env, a, root, id)?;
            set_bool(
                env,
                &v,
                "setEnabled",
                !busy && (id != "chat_send" || s.active),
            )?;
        }
        Ok(())
    }
    pub(super) fn chat_command(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
        c: Command,
    ) -> Result<()> {
        use Command::*;
        let s = &mut self.chat;
        let c = if c == Send && s.models.is_empty() {
            Model
        } else {
            c
        };
        if let Some(draft) = &self.composer {
            s.draft = text(env, draft)?;
        }
        if c == Back {
            return self.pop_page(env, a, store);
        }
        if c == Usage {
            if browse(env, a, "https://chatgpt.com/settings/usage").is_ok() {
                return Ok(());
            }
            let _ = env.exception_clear();
            s.status = "Нужен браузер.".into();
        } else if let Some(job) = &s.job {
            if c == Cancel && job.command == Login {
                job.cancel.store(true, Ordering::Release);
                s.status = "Отменяю вход…".into();
            }
        } else {
            s.status.clear();
            match c {
                Clear => {
                    s.history.clear();
                    s.draft.clear();
                }
                Model if !s.models.is_empty() => {
                    s.index = (s.index + 1) % s.models.len();
                }
                Notes | Day => match attachment(store, c) {
                    Ok(v) if v.is_empty() => {
                        s.status = if c == Notes {
                            "Нет активных заметок с разрешением «Для ИИ»."
                        } else {
                            "Сегодня нет запланированных блоков."
                        }
                        .into()
                    }
                    Ok(v) if v.len() + s.draft.len() + 2 <= 48000 => {
                        if !s.draft.is_empty() {
                            s.draft.push_str("\n\n");
                        }
                        s.draft.push_str(&v);
                        s.status = "Текст добавлен. Проверь его перед отправкой.".into();
                    }
                    Ok(_) => s.status = "Слишком много текста. Сократи выборку.".into(),
                    Err(_) => s.status = "Не удалось прочитать данные.".into(),
                },
                Send if s.draft.trim().is_empty() || s.draft.len() > 48000 => {
                    s.status = "Напиши сообщение размером до 48 КБ.".into()
                }
                Send | Model | Login | Logout => {
                    if let Err(msg) = s.start(env, a, self.private_dir.join("assistant.sealed"), c)
                    {
                        let _ = env.exception_clear();
                        s.status = msg.into();
                    }
                }
                _ => {}
            }
        }
        self.show(env, a, store, Page::Chat)
    }
    pub(super) fn poll_chat(&mut self, env: &mut JNIEnv, a: &JObject, store: &Store) -> Result<()> {
        let s = &mut self.chat;
        let Some(job) = &s.job else { return Ok(()) };
        let result = match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return Ok(()),
            Err(_) => Err("Запрос прерван."),
            Ok(r) => r,
        };
        s.job = None;
        s.status.clear();
        s.loaded = false;
        match result {
            Ok(Outcome::Models(models)) => {
                s.models = models;
                s.index = 0;
                s.active = true;
            }
            Ok(Outcome::Answer(answer)) => {
                s.history.push((std::mem::take(&mut s.draft), answer));
                if s.history.len() > 4 {
                    s.history.remove(0);
                }
            }
            Ok(Outcome::Logout(revoked)) => {
                *s = Assistant::default();
                s.status = if revoked {
                    "Вы вышли из ChatGPT."
                } else {
                    "Сессия очищена на устройстве. Сервер не подтвердил отзыв доступа."
                }
                .into();
            }
            Err(msg) => {
                s.status = msg.into();
            }
        }
        if self.page == Page::Chat {
            self.show(env, a, store, Page::Chat)?;
        }
        Ok(())
    }
}
