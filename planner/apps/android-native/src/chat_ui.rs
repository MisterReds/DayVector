use planner_local_store::task_import::{Batch, Receipt};
use planner_local_store::PlanDecision;
use crate::plan_memory::Memo;
#[path = "plan_ui.rs"]
mod plan_ui;
#[path = "chat_text.rs"]
mod chat_text;
#[path = "voice_ui.rs"]
mod voice_ui;
#[path = "chat_space.rs"]
mod chat_space;
use super::super::{background, chat_file, portable_file};
use crate::full_analysis::{self, Prepared, Update};
use crate::{
    assignments::{self, Request, Vault},
    reply,
};
use uuid::Uuid;
const OVERVIEW_DEFAULT:&str="Объясни структуру базы, основные количества, состояния и пропуски. Отдели точные данные от предположений.";
const FULL_DEFAULT:&str="Проанализируй все доступные таблицы. Опиши содержание, связи и иерархию, историю изменений, удалённые и завершённые записи, пропуски и важные выводы.";
use super::{super::sync_credentials::Sealed, *};
use crate::chat::{self, Pending, Profile};
use crate::conversation::{context_for, Draft, Item, Meta, Scope, Turn};
use crate::model_list::ModelList;
use plan_ui::Proposal;
use planner_domain::PlanTarget;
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
    Camera,
    Mic,
    VoiceCancel,
    VoiceDone,
    ForgetVoice,
    ForgetGiga,
    Giga,
    Whisper,
    External,
    Files,
    Contents,
    Import,
    CommitImport,
    OpenReceipt(i64,i64),
    Access,
    Manual,
    Overview,
    SaveText,
    Estimate,
    FreshAnalysis,
    Analyze,
    Orders,
    Detail(usize),
    Resume(Uuid),
    ReadOrder(usize, Uuid),
    Forget,
    DeleteOrder(Uuid),
    LastJson,
    ForgetJson,
    SendWithout,
    ExportMenu,
    ExportJson,
    ExportTxt,
    Unfile,
    Reject,
    Decision(Uuid),
    Login,
    Logout,
    Model,
    Select(usize),
    ChoicePage(usize),
    FilterContext(Option<crate::context_picker::Section>, bool),
    Expand(usize),
    More,
    Clear,
    Add,
    Remove,
    Plan,
    Gap,
    Steps,
    Action,
    Send,
    Usage,
    Back,
}
#[derive(Default, Clone, Copy, PartialEq)]
enum Panel {
    #[default]
    Feed,
    Consent(bool),
    Review,
    Undo(Uuid,u16),
    Models,
    Settings,
    ConfirmAnalysis,
    MissingFile,
    Existing(usize),
    Orders,
    Detail(usize),
    ConfirmDelete(usize),
    ConfirmImport,
    MapImport,
    ConfirmExport,
    ConfirmClear,
    ConfirmLogout,
    Attach,
    Archive,
}
struct Choice {
    item: Item,
    check: GlobalRef,
    toggle: GlobalRef,
    expanded: bool,
}
impl Choice {
    fn display(&self, env: &mut JNIEnv) -> Result<()> {
        let short = self
            .item
            .text
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(110)
            .collect::<String>();
        let long = short != self.item.text;
        visible(env, self.toggle.as_obj(), long)?;
        if !long || self.expanded {
            set_text(env, self.check.as_obj(), &self.item.text)?;
        } else {
            set_text(env, self.check.as_obj(), &format!("{short}…"))?;
        }
        button_text(
            env,
            self.toggle.as_obj(),
            if self.expanded {
                "Свернуть"
            } else {
                if self.item.text.ends_with("[превью сокращено]") {
                    "Развернуть превью"
                } else {
                    "Показать полностью"
                }
            },
        )
    }
}
pub(super) struct Views {
    space: chat_space::Space,
    root: GlobalRef,
    feed: GlobalRef,
    viewport: i32,
    draft: GlobalRef,
    panel: Panel,
    choice_page: usize,
    choices: chat_choices::Choices,
    picked: Vec<Item>,
    options: Vec<Choice>,
    review: Vec<GlobalRef>,
    decisions: Vec<(GlobalRef,Command)>,
    follow: Option<(i32, i32)>,
    dirty: bool,
    scroll: Option<GlobalRef>,
    answer: Option<GlobalRef>,
    wait_second: Option<u64>,
}
enum Outcome {
    Import(Batch,bool),
    Imported(Option<Receipt>,Option<Turn>,bool),
    Permission(Box<crate::agent::Paused>),
    Estimate(Prepared, Vec<assignments::Card>),
    Saved(String),
    Attached(Arc<crate::document::Document>, String),
    Models(String, Vec<(String, String)>),
    Answer(String,crate::agent::Sources),
    Unsaved(String,crate::agent::Sources),
    Logout(bool),
    Orders(Vec<assignments::Card>),
    Report(usize, String),
}
struct Job {
    started:std::time::Instant,
    gate: Arc<chat::ReplyGate>,
    finished: Arc<std::sync::OnceLock<bool>>,
    proposal:Arc<std::sync::OnceLock<Memo>>,
    meta:Meta,
    rx: Receiver<R<Outcome>>,
    deltas: Receiver<Update>,
    cancel: Arc<AtomicBool>,
    checkpoint: Arc<AtomicBool>,
    command: Command,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
type WaitingLookup = Rc<std::cell::Cell<Option<Box<crate::agent::Paused>>>>;
#[derive(Default, Clone)]
pub(super) struct Assistant {
    pub(super) day: Option<i64>,
    voice: voice_ui::Voice,
    job: Option<Rc<Job>>,
    reader: Option<Rc<chat_file::Reader>>,
    has_context: bool,
    selection: Option<Rc<chat_file::Selection>>,
    proposal: Option<Proposal>,
    history: Vec<Turn>,
    scope:Scope,
    shared_notes:Option<Vec<(String,i64)>>,
    waiting: Option<WaitingLookup>,
    draft: Draft,
    pending: Option<Draft>,
    prepared: Option<Arc<Prepared>>,
    partial: String,
    status: String,
    catalog: ModelList,
    booting: Option<Rc<Receiver<R<Boot>>>>,
    active: bool,
    loaded: bool,
    last_json: bool,
    recover: bool,
    batch: Option<Arc<Batch>>,
    import_request: Option<String>,
    import_continue:bool,
    transferred: Option<Receipt>,
    restored: bool,
    orders: Vec<assignments::Card>,
    report: String,
    matching_resume: Option<Uuid>,
}
impl Assistant {
    pub(super) fn day_label(&self) -> Option<&'static str> {
        use Command::*;
        let Some(job)=&self.job else {
            return self.proposal.as_ref().map(|_|"Ассистент · проверить план");
        };
        let writing=match job.command {
            Send|Analyze|Resume(_)=>false,
            Import|CommitImport|Overview|Estimate|ExportJson|ExportTxt|SaveText|LastJson=>true,
            _=>return None,
        };
        if job.cancel.load(Ordering::Acquire) {
            return Some(if job.finished.get().is_some() {"Ассистент · запрос остановлен"}else{"Ассистент · останавливаю…"});
        }
        Some(match (job.finished.get(),writing) {
            (Some(false),_)=>"Ассистент · открыть сообщение об ошибке",
            (Some(true),true)=>"Файл · открыть результат",
            (Some(true),false)=>"Ассистент · ответ готов",
            (None,true)=>"Ассистент · работа с файлом…",
            (None,false)=>"Ассистент · готовлю ответ…",
        })
    }
}
const LAST: &str = "last-json.sealed";
fn attach_json(
    env: &mut JNIEnv,
    resolver: &JObject,
    uri: &GlobalRef,
    name: &str,
    path: &Path,
) -> R<Outcome> {
    let file = portable_file::reopen_download(env, resolver, uri)
        .map_err(|_| "Не удалось открыть JSON. Выбери его через «+».")?;
    let size = file.metadata().map_err(|_| STORAGE)?.len();
    if size > 512 * 1024 * 1024 {
        return Err("JSON больше 512 МБ.");
    }
    let doc =
        crate::document::Document::export(name, file, size as usize, path.parent().ok_or(STORAGE)?)
            .map_err(|_| "Не удалось проверить JSON. Выбери исходную выгрузку.")?;
    Ok(Outcome::Attached(
        Arc::new(doc),
        format!("Подключён JSON из Загрузки/DayVector/{name}. Задай вопрос."),
    ))
}
fn orders(env: &mut JNIEnv, path: &Path, profile: &Profile) -> R<Vault> {
    use ring::rand::{SecureRandom, SystemRandom};
    if !profile.active() || profile.owner().is_empty() {
        return Err("Сначала войди в ChatGPT.");
    }
    let dir = path.parent().ok_or(STORAGE)?;
    let key_path = dir.join("analysis-key.sealed");
    let key = match Sealed::read_chat(env, &key_path).map_err(|_| STORAGE)? {
        Some(data) => {
            let (owner, key): (String, [u8; 32]) =
                serde_json::from_str(&data).map_err(|_| STORAGE)?;
            if owner != profile.owner() {
                return Err("Поручения принадлежат другому аккаунту.");
            }
            Zeroizing::new(key)
        }
        None => {
            if dir.join(assignments::ROOT).exists() {
                return Err(STORAGE);
            }
            let mut key = Zeroizing::new([0u8; 32]);
            SystemRandom::new()
                .fill(key.as_mut())
                .map_err(|_| STORAGE)?;
            let record =
                Zeroizing::new(serde_json::to_vec(&(profile.owner(), &*key)).map_err(|_| STORAGE)?);
            Sealed::save_chat(env, &key_path, &record).map_err(|_| STORAGE)?;
            key
        }
    };
    Vault::open(dir, &*key)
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
// NativeActivity callbacks all run on the main looper. Move the channels and
// draft across recreation without retaining Views, picker grants or Activity.
thread_local! {
    static PARKED: std::cell::RefCell<Option<Assistant>> = const { std::cell::RefCell::new(None) };
}
impl Ui {
    pub(in crate::android) fn park_chat(&mut self) {
        if self.chat.pending.is_some() || self.chat.waiting.is_some() || self.chat.batch.is_some() {
            let mut chat = std::mem::take(&mut self.chat);
            chat.voice = Default::default();
            chat.selection = None;
            chat.reader = None;
            PARKED.with(|slot| slot.replace(Some(chat)));
        }
    }
    pub(in crate::android) fn reconnect_chat(&mut self) -> Page {
        let page = self.start_page();
        if let Some(chat) = PARKED.with(|slot| slot.take()) {
            self.chat = chat;
        } else if self.private_dir.join(reply::FILE).is_file() && !background::running() {
            self.chat.recover = true;
        } else {
            return page;
        }
        self.history.push((page, Default::default()));
        Page::Chat
    }
}
const HISTORY: &str = "conversation-v1.sealed";
const READ_HISTORY: &str = "dayvector.open-saved-conversation.v1";
fn clear_history(path: &Path) -> R<()> {
    for name in [reply::FILE, HISTORY] {
        if let Err(e) = std::fs::remove_file(path.with_file_name(name)) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err("Не удалось удалить переписку. Повтори очистку.");
            }
        }
    }
    Ok(())
}
enum Boot {
    History(Vec<Turn>),
    Local(Option<ModelList>),
    Fresh(String, Vec<(String, String)>),
}

fn restore(env: &mut JNIEnv, path: &Path, recover: bool, tx: &mpsc::Sender<R<Boot>>) -> R<()> {
    // Serialize access to refresh tokens. The network catalog request
    // does not hold the session lock or block an outgoing chat request.
    let guard = ACCESS.lock().map_err(|_| STORAGE)?;
    let mut profile = load(env, path)?;
    if !profile.active() {
        return Ok(());
    }
    let mut turns = match Sealed::read_chat(env, &path.with_file_name(HISTORY)) {
        Ok(Some(record)) => {
            crate::conversation::restore(profile.owner(), &record).unwrap_or_default()
        }
        Ok(None) => Vec::new(),
        Err(_) => {
            let _ = env.exception_clear();
            let _ = tx.send(Err("Не удалось открыть историю чата."));
            Vec::new()
        }
    };
    if recover {
        let saved = path.with_file_name(reply::FILE);
        if let Ok(Some(record)) = Sealed::read_chat(env, &saved) {
            if let Some(answer) = reply::decode(profile.owner(), &record) {
                turns.push(Turn {
                    meta:Meta{scope:Scope{file:Scope::fresh(),..Default::default()},..Default::default()},
                    plan:None,
                    question: "Предыдущий запрос".into(),
                    caption: String::new(),
                    answer: answer.into(),
                });
            } else if record.as_str() == READ_HISTORY && turns.is_empty() {
                let _ = tx.send(Err("Не удалось восстановить ответ."));
            }
        } else {
            let _ = env.exception_clear();
        }
    }
    if !turns.is_empty() {
        let _ = tx.send(Ok(Boot::History(turns)));
    }
    let cached = match Sealed::read_chat(env, &path.with_file_name("assistant-models.sealed")) {
        Ok(Some(value)) => ModelList::decode(&value, profile.owner()),
        Ok(None) => None,
        Err(_) => {
            let _ = env.exception_clear();
            None
        }
    };
    let fresh = cached.as_ref().is_some_and(ModelList::fresh);
    if tx.send(Ok(Boot::Local(cached))).is_err() || fresh {
        return Ok(());
    }
    let http = chat::http()?;
    if profile.refresh(&http)? {
        save(env, path, &profile)?;
    }
    drop(guard);
    let entries = profile.models(&http)?;
    let _ = tx.send(Ok(Boot::Fresh(profile.owner().to_owned(), entries)));
    Ok(())
}

impl Assistant {
    fn boot(&mut self, env: &mut JNIEnv, dir: &Path) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.last_json = dir.join(LAST).exists();
        let path = dir.join("assistant.sealed");
        if !path.exists() {
            return;
        }
        let Ok(vm) = env.get_java_vm() else {
            self.status = STORAGE.into();
            return;
        };
        let (tx, rx) = mpsc::channel();
        let recover = self.recover;
        let result = std::thread::Builder::new()
            .name("assistant-startup".into())
            .spawn(move || {
                let outcome = vm
                    .attach_current_thread()
                    .map_err(|_| STORAGE)
                    .and_then(|mut env| restore(&mut env, &path, recover, &tx));
                if let Err(msg) = outcome {
                    let _ = tx.send(Err(msg));
                }
            });
        if result.is_ok() {
            self.booting = Some(Rc::new(rx))
        } else {
            self.status = STORAGE.into();
        }
    }

    fn remember(&mut self, env: &mut JNIEnv, dir: &Path) {
        let result = serde_json::to_vec(&self.catalog)
            .ok()
            .filter(|data| data.len() < 60 * 1024)
            .and_then(|data| {
                Sealed::save_chat(env, &dir.join("assistant-models.sealed"), &data).ok()
            });
        if result.is_none() {
            let _ = env.exception_clear();
            self.status = "Не удалось запомнить выбор модели на устройстве.".into();
        }
    }

    fn poll_boot(&mut self, env: &mut JNIEnv, dir: &Path) -> bool {
        self.boot(env, dir);
        let Some(rx) = self.booting.clone() else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    self.booting = None;
                    return true;
                }
                Ok(Ok(Boot::History(turns))) => {
                    self.history = turns;
                    self.restored = true;
                }
                Ok(Ok(Boot::Local(cached))) => {
                    self.active = true;
                    if let Some(list) = cached {
                        self.catalog = list;
                    }
                }
                Ok(Ok(Boot::Fresh(owner, entries))) => {
                    if self.active
                        && !self
                            .job
                            .as_ref()
                            .is_some_and(|j| j.command == Command::Logout)
                    {
                        self.catalog.update(owner, entries);
                        self.remember(env, dir);
                    }
                }
                Ok(Err(message)) => {
                    if self.catalog.entries.is_empty() {
                        self.status = message.into();
                    }
                }
            }
            changed = true;
        }
    }
}

pub(super) fn browse(env: &mut JNIEnv, a: &JObject, url: &str) -> Result<()> {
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
    fn start(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        path: PathBuf,
        cmd: Command,
        question: String,
    ) -> R<()> {
        let mut pending = None;
        if cmd == Command::Login {
            let _lock = ACCESS
                .try_lock()
                .map_err(|_| "Дождись завершения предыдущего запроса.")?;
            let mut profile = load(env, &path)?;
            if profile.host.is_empty() {
                profile.host = uuid::Uuid::new_v4().urn().to_string();
                save(env, &path, &profile)?;
            }
            let (listener, url) = Pending::start(&profile)?;
            browse(env, a, url.as_str()).map_err(|_| "Для входа нужен установленный браузер.")?;
            pending = Some((listener, profile));
        }
        let vm = env.get_java_vm().map_err(|_| STORAGE)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let checkpoint = Arc::new(AtomicBool::new(matches!(cmd, Command::Resume(_))));
        let saved = checkpoint.clone();
        let model = self.catalog.current().map(|m| m.0.clone());
        let account = self.catalog.account().to_owned();
        let resumed = self.waiting.take().and_then(|lookup|lookup.take());
        if self.draft.file.is_none() {self.scope.file=None;}
        else if self.scope.file.is_none(){self.scope.file=Scope::fresh();}
        let mut meta=Meta{scope:self.scope,..Meta::default()};
        let awaiting_next=self.import_continue;
        let last_import=self.history.iter().rev().find_map(|t|t.meta.receipt);
        if matches!(cmd,Command::Resume(_)|Command::Analyze) || self.draft.has_single_use_inputs() {
            // Do not replay one-shot selections as text after they are gone.
            meta.scope.file=Scope::fresh();
        }
        let history = context_for(&self.history,self.scope);
        // Resolve once against the exact message. Do not retain the input file.
        let targets=Draft{items:if cmd==Command::Send{self.draft.items.clone()}else{Vec::new()},..Default::default()};
        let proposal=Arc::new(std::sync::OnceLock::new());
        let resolved=proposal.clone();
        let gate=Arc::new(chat::ReplyGate::default());
        let save_reply=gate.clone();
        let finished=Arc::new(std::sync::OnceLock::new());
        let report=finished.clone();
        let archive = if matches!(cmd, Command::Send | Command::Analyze | Command::Resume(_) | Command::CommitImport) {
            self.history.clone()
        } else {
            Vec::new()
        };
        let mut original = if cmd==Command::CommitImport {self.import_request.clone().unwrap_or_else(||"Перенести задачи из файла".into())}else if cmd == Command::Send {
            self.draft.text.clone()
        } else {
            question.clone()
        };
        let mut label = self.draft.caption();
        let batch = if cmd == Command::CommitImport {
            self.batch.take()
        } else {
            None
        };
        let file = self.draft.file.clone();
        let prepared = if cmd == Command::SaveText {
            self.prepared.clone()
        } else if cmd == Command::Analyze {
            self.prepared.take()
        } else {
            None
        };
        let resolver = if matches!(
            cmd,
            Command::LastJson | Command::ExportJson | Command::ExportTxt | Command::SaveText
        ) {
            if !portable_file::export_supported(env).unwrap_or(false) {
                return Err("Сохранение файлов доступно с Android 10.");
            }
            let obj = portable_file::resolver(env, a).map_err(|_| STORAGE)?;
            Some(env.new_global_ref(obj).map_err(|_| STORAGE)?)
        } else {
            None
        };
        let long = if cmd == Command::Send {
            self.draft.long_file()?
        } else {
            None
        };
        let ticket = if matches!(cmd, Command::Send | Command::Analyze | Command::Resume(_)) {
            Some(background::Ticket::begin(env,a,&path,cancel.clone(),cmd!=Command::Send)
                .map_err(|_|"Не удалось запустить фоновую обработку. Проверь, завершён ли предыдущий запрос.")?)
        } else {
            None
        };
        let (progress, deltas) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("dayvector-chat".into())
            .spawn(move || {
                let mut owner = None;
                let receipt = path.with_file_name(reply::FILE);
                let mut result = (|| -> R<Outcome> {
                    if cmd==Command::Import {
                        let doc=file.as_deref().ok_or("Выбери базу.")?;
                        return super::import_ui::preview(doc,&stop,&path.with_file_name("planner.sqlite3")).map(|b|Outcome::Import(b,false));
                    }
                    if cmd==Command::CommitImport {
                        let mut store=Store::open(&path.with_file_name("planner.sqlite3")).map_err(|_|STORAGE)?;
                        let batch=batch.ok_or("Открой импорт заново.")?;
                        // A recognized transfer is a link to an existing group.
                        // Never submit the batch again or treat it as new writes.
                        let (report, previous)=if let Some(known)=batch.previous_import() {
                            let current=batch.receipt(&store).ok().flatten().filter(|r|r==known)
                                .ok_or("Перенос изменился. Сверь файл заново.")?;
                            (Some(current),true)
                        }else{
                            let (added,_)=batch.apply(&mut store)?;
                            let report=batch.receipt(&store).ok().flatten();
                            (report,added==0)
                        };
                        let turn=report.as_ref().map(|r|
                            Turn::transfer(original.clone(),label.clone(),meta.scope,r,awaiting_next,previous));
                        let persisted=turn.as_ref().is_some_and(|t|{
                            let Ok(_lock)=ACCESS.lock() else{return false;};
                            let Ok(mut env)=vm.attach_current_thread() else{return false;};
                            let Ok(profile)=load(&mut env,&path) else{return false;};
                            if !profile.active() || account!=profile.owner(){return false;}
                            let sealed=crate::conversation::snapshot_with(profile.owner(),&archive,&t.question,&t.caption,&t.answer,None,t.meta)
                                .map(Zeroizing::new).is_some_and(|bytes|Sealed::save_chat(&mut env,&path.with_file_name(HISTORY),&bytes).is_ok());
                            if !sealed{let _=env.exception_clear();}
                            sealed
                        });
                        return Ok(Outcome::Imported(report,turn,persisted));
                    }
                    if cmd==Command::SaveText {
                        let report=prepared.as_ref().and_then(|p|p.overview.as_deref()).ok_or("Сначала открой обзор базы.")?;
                        let mut env=vm.attach_current_thread().map_err(|_|STORAGE)?;
                        let name=format!("overview-{}.txt",&uuid::Uuid::new_v4().simple().to_string()[..12]);
                        portable_file::save_text(&mut env,resolver.as_ref().ok_or(STORAGE)?.as_obj(),&name,report)
                            .map_err(|_|"Не удалось сохранить TXT. Проверь свободное место.")?;
                        return Ok(Outcome::Saved(format!("Сохранено в Загрузки/DayVector/{name}")));
                    }
                    if matches!(cmd, Command::Estimate | Command::ExportJson | Command::ExportTxt | Command::Overview) {
                        let doc = file.as_deref().ok_or("Выбери базу.")?;
                        let tables = doc.tables().collect::<Vec<_>>();
                        if cmd == Command::Overview {
                            let wal=doc.archive.as_ref().is_some_and(|a|a.wal);
                            return full_analysis::overview(&tables,wal,&stop).map(|p| Outcome::Estimate(p,Vec::new()));
                        }
                        if cmd == Command::Estimate {
                            let prepared = full_analysis::estimate(&tables, &stop)?;
                            let cards = if path.with_file_name(assignments::ROOT).is_dir() {
                                let _guard = ACCESS.lock().map_err(|_| STORAGE)?;
                                let mut env = vm.attach_current_thread().map_err(|_| STORAGE)?;
                                let profile = load(&mut env,&path)?;
                                orders(&mut env,&path,&profile)?.list()?
                            } else { Vec::new() };
                            return Ok(Outcome::Estimate(prepared,cards));
                        }
                        let resolver = resolver.as_ref().ok_or(STORAGE)?;
                        let mut env = vm.attach_current_thread().map_err(|_| STORAGE)?;
                        let txt=cmd==Command::ExportTxt;
                        let (ext,mime)=if txt {("txt","text/plain")}else{("json","application/json")};
                        let name = format!(
                            "tables-{}.{ext}",
                            &uuid::Uuid::new_v4().simple().to_string()[..12]
                        );
                        let wal = doc.archive.as_ref().is_some_and(|a| a.wal);
                        let mut n = 0;
                        let mut failure = "Файл не сохранён. Проверь свободное место.";
                        let uri=portable_file::save_download(&mut env, resolver.as_obj(), &name,mime, |file| {
                            let writer=std::io::BufWriter::new(file);
                            n = if txt { full_analysis::export_text(writer,&tables,wal,&stop) }
                            else {planner_local_store::sqlite_preview::export_json(writer,&tables,wal,&stop)}
                            .map_err(|e| {
                                failure = e;
                                e
                            })?;
                            Ok(())
                        })
                        .map_err(|_| failure)?;
                        if !txt {
                            let connected=(||->R<Outcome>{
                                let _guard=ACCESS.lock().map_err(|_|STORAGE)?;
                                let profile=load(&mut env,&path)?;
                                let raw=env.call_method(uri.as_obj(),"toString","()Ljava/lang/String;",&[]).and_then(|x|x.l()).map_err(|_|STORAGE)?;
                                let location:String=env.get_string(&jni::objects::JString::from(raw)).map_err(|_|STORAGE)?.into();
                                let record=serde_json::to_vec(&(profile.owner(),&location,&name)).map_err(|_|STORAGE)?;
                                Sealed::save_chat(&mut env,&path.with_file_name(LAST),&record).map_err(|_|STORAGE)?;
                                attach_json(&mut env,resolver.as_obj(),&uri,&name,&path)
                            })();
                            return connected.or_else(|_|Ok(Outcome::Saved(format!("Сохранён в Загрузки/DayVector/{name}. JSON не подключён, осталось прежнее вложение."))));
                        }
                        return Ok(Outcome::Saved(format!(
                            "Сохранено строк {n} · Загрузки/DayVector/{name}"
                        )));
                    }
                    let _guard = ACCESS.lock().map_err(|_| STORAGE)?;
                    let mut env = vm.attach_current_thread().map_err(|_| STORAGE)?;
                    let (pending, mut profile) = match pending {
                        Some((listener, profile)) => (Some(listener), profile),
                        None => (None, load(&mut env, &path)?),
                    };
                    if cmd==Command::Send && (account.is_empty() || account!=profile.owner()){
                        return Err("Аккаунт изменился. Открой новый чат.");
                    }
                    if cmd==Command::LastJson {
                        let record=Sealed::read_chat(&mut env,&path.with_file_name(LAST)).map_err(|_|STORAGE)?.ok_or(STORAGE)?;
                        let (owner,location,name):(String,String,String)=serde_json::from_str(&record).map_err(|_|STORAGE)?;
                        if !profile.active() || owner!=profile.owner(){return Err("Этот экспорт принадлежит другому аккаунту.");}
                        let value=env.new_string(location).map_err(|_|STORAGE)?;
                        let raw=env.call_static_method("android/net/Uri","parse","(Ljava/lang/String;)Landroid/net/Uri;",&[JValue::Object(&value)]).and_then(|v|v.l()).map_err(|_|STORAGE)?;
                        let uri=env.new_global_ref(raw).map_err(|_|STORAGE)?;
                        return attach_json(&mut env,resolver.as_ref().ok_or(STORAGE)?.as_obj(),&uri,&name,&path);
                    }
                    if matches!(cmd,Command::Orders|Command::DeleteOrder(_)|Command::ReadOrder(..)){
                        let vault=orders(&mut env,&path,&profile)?;
                        match cmd{
                            Command::DeleteOrder(id)=>vault.delete(id)?,
                            Command::ReadOrder(i,id)=>return Ok(Outcome::Report(i,vault.get(id)?.read("answer")?)),
                            _=>{}
                        }
                        return vault.list().map(Outcome::Orders);
                    }
                    if cmd == Command::Logout {
                        clear_history(&path)?;
                        let _=std::fs::remove_file(path.with_file_name(LAST));
                        let root=path.with_file_name(assignments::ROOT);
                        if root.exists(){std::fs::remove_dir_all(&root).map_err(|_|"Не удалось очистить поручения. Повтори выход.")?;}
                        let key=path.with_file_name("analysis-key.sealed");
                        if key.exists(){std::fs::remove_file(key).map_err(|_|STORAGE)?;}
                        let revoked = chat::http().and_then(|http| profile.revoke(&http)).is_ok();
                        profile.clear();
                        let _ = std::fs::remove_file(&receipt);
                        save(&mut env, &path, &profile)?;
                        let _ =
                            std::fs::remove_file(path.with_file_name("assistant-models.sealed"));
                        return Ok(Outcome::Logout(revoked));
                    }
                    let vault;
                    let order=if matches!(cmd,Command::Analyze|Command::Resume(_)){
                        vault=orders(&mut env,&path,&profile)?;
                        Some(if let Command::Resume(id)=cmd{
                            vault.get(id)?
                        }else{
                            let doc=file.as_deref().ok_or("Выбери базу.")?;
                            let prepared=prepared.as_deref().ok_or("Повтори проверку базы.")?;
                            let title=if prepared.overview.is_some(){format!("Обзор · {}",doc.label)}else{doc.label.clone()};
                            let req=Request::new(title,question.clone(),model.clone().ok_or("Выбери модель.")?,prepared.size,doc.archive.as_ref().is_some_and(|a|a.wal),prepared.fingerprint);
                            let tables=doc.tables().collect::<Vec<_>>();
                            vault.create(req,|o|full_analysis::stage(&tables,prepared,o,&stop))?
                        })
                    }else{None};
                    if order.is_some(){
                        saved.store(true,Ordering::Release);
                        let _=progress.send(Update::Status("Поручение сохранено. Начинаю разбор…".into()));
                    }
                    if ticket.is_some() {
                        if let Some(job)=&order{original=job.request.question.clone();label=job.request.title.clone();}
                        owner = Some(profile.owner().to_owned());
                        let marker = reply::encode(profile.owner(),order.as_ref().map(|_|"Проверь «Поручения». Если разбор прервался, его можно продолжить без исходного файла."));
                        if Sealed::save_chat(&mut env, &receipt, marker.as_bytes()).is_err() {
                            let _ = env.exception_clear();
                        }
                    }
                    if cmd==Command::Send && stop.load(Ordering::Acquire){return Err(chat::STOPPED);}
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
                    if let Some(order)=order {
                        let recovery=matches!(cmd,Command::Resume(_)) && order.needs_recovery(order.completed()?)?;
                        // Empty marker preserves fragment boundaries across a process restart.
                        if recovery {order.write("error","")?;}
                        let analysis = profile
                            .analyze_all(
                                &order,
                                recovery,
                                &stop,
                                |msg| {
                                    if let (Some(t), Update::Status(stage)) = (&ticket, &msg) {
                                        t.stage(stage);
                                    }
                                    let _ = progress.send(msg);
                                },
                            )
                            .map(|answer|Outcome::Answer(answer,Default::default()));
                        if let Err(reason) = &analysis {
                            if !stop.load(Ordering::Acquire) {
                                let _ = order.write("error", reason);
                            }
                        }
                        return analysis;
                    }
                    if cmd == Command::Send {
                        use crate::agent::{Session,Reply};
                        let store=Store::open(&path.with_file_name("planner.sqlite3")).map_err(|_|STORAGE)?;
                        let session=Session{db:&store,doc:file.as_deref(),stop:&stop,access:meta.scope.planner.is_some(),receipt:last_import,targets,resumed};
                        let reply=profile.ask(session,&model.ok_or("Выбери модель.")?,&history,&question,long.as_ref(),|msg|{
                            if let (Some(t),Update::Status(stage)|Update::Action(stage))=(&ticket,&msg){t.stage(stage);}
                            let _=progress.send(msg);
                        })?;
                        return Ok(match reply{
                            Reply::Text(text,reads)=>Outcome::Answer(text,reads),
                            Reply::Plan(memo,reads)=>{
                                let answer=plan_ui::summary(&memo)?;
                                let _=resolved.set(memo);
                                Outcome::Answer(answer,reads)
                            }
                            Reply::Access(lookup)=>Outcome::Permission(lookup),
                            Reply::Import(b,next)=>Outcome::Import(*b,next)
                        });
                    }
                    Ok(Outcome::Models(
                        profile.owner().to_owned(),
                        profile.models(&http)?,
                    ))
                })();
                if cmd==Command::Send && (!save_reply.claim() || stop.load(Ordering::Acquire)) {
                    stop.store(true,Ordering::Release);
                    result=Err(chat::STOPPED);
                }
                if let Some(ticket) = ticket {
                    if let (Some(owner), Ok(Outcome::Answer(answer,reads))) = (owner, &result) {
                        let meta=Meta{sources:*reads,..meta};
                        if let Ok(mut env) = vm.attach_current_thread() {
                            let memo=resolved.get().cloned();
                            let persisted=crate::conversation::snapshot_with(&owner,&archive,&original,&label,answer,memo,meta)
                                .map(Zeroizing::new)
                                .is_some_and(|bytes|Sealed::save_chat(&mut env,&path.with_file_name(HISTORY),&bytes).is_ok());
                            if !persisted {let _=env.exception_clear();}
                            let record=Zeroizing::new(if persisted{READ_HISTORY.to_owned()}else{reply::encode(&owner,Some(answer))});
                            if !persisted{result=Ok(Outcome::Unsaved(answer.clone(),*reads));}
                            if Sealed::save_chat(&mut env, &receipt, record.as_bytes()).is_err() {
                                let _ = env.exception_clear();
                                let _ = std::fs::remove_file(&receipt);
                            }
                        }
                    } else {
                        let _ = std::fs::remove_file(&receipt);
                    }
                    ticket.complete(result.is_ok());
                }
                let _=report.set(result.is_ok());
                let _ = tx.send(result);
            })
            .map_err(|_| "Не удалось запустить запрос.")?;
        self.job = Some(Rc::new(Job {
            started:std::time::Instant::now(),
            gate,
            finished,
            proposal,
            meta,
            rx,
            deltas,
            cancel,
            checkpoint,
            command: cmd,
        }));
        self.status = match cmd {
            Command::Login => "Подтверди вход в браузере и вернись сюда.",
            Command::Send
                if self
                    .draft
                    .file
                    .as_ref()
                    .is_some_and(|d| d.tables().next().is_some()) =>
            {
                "Читаю структуру таблиц…"
            }
            Command::LastJson => "Проверяю JSON…",
            Command::Import => "Проверяю задачи на телефоне…",
            Command::CommitImport => "Проверяю итог переноса…",
            Command::Overview => "Считаю строки на телефоне…",
            Command::SaveText => "Сохраняю TXT…",
            Command::Estimate => "Проверяю число строк и объём…",
            Command::Analyze => "Сохраняю части для продолжения…",
            Command::Resume(_) => "Продолжаю разбор…",
            Command::Orders | Command::ReadOrder(..) => "Открываю поручения…",
            Command::DeleteOrder(_) => "Удаляю поручение…",
            Command::ExportJson | Command::ExportTxt => "Сохраняю таблицы…",
            Command::Send => "",
            Command::Logout => "Завершаю сеанс…",
            _ => "Обновляю список моделей…",
        }
        .into();
        Ok(())
    }
}
fn has_context(store: &Store, selected: Option<i64>) -> Result<bool> {
    let today = time::day(time::now())?;
    let mut days = vec![today, time::day(today.end_utc())?];
    if let Some(at) = selected {
        days.push(time::day(at)?);
    }
    Ok(store.has_chat_context(&days)?)
}
#[path = "chat_choices.rs"]
mod chat_choices;
use chat_choices::attachments;
impl Assistant {
    fn begin(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        path: PathBuf,
        cmd: Command,
        question: String,
    ) -> bool {
        if let Err(msg) = self.start(env, a, path, cmd, question) {
            let _ = env.exception_clear();
            self.status = msg.into();
            return false;
        }
        true
    }
    fn next_step(&self)->bool{
        self.draft.text.trim().is_empty()&&self.draft.items.is_empty()&&self.history.last().is_some_and(|t|{
            // A newly attached, previously unrelated source must never be
            // included in a continuation with a single tap.
            let has_file=t.meta.scope.file.is_some();
            has_file==self.draft.file.is_some() && t.can_continue(self.scope)
        })
    }
    fn refresh_decisions(&mut self,store:&Store){
        self.scope.check_notes(store,&mut self.shared_notes);
        for turn in &mut self.history {turn.refresh(store);}
        for turn in &mut self.history{
            if let Some(memo)=&mut turn.plan{
                memo.decision=store.plan_decision(memo.id()).ok();
                if turn.answer.starts_with("**Предлагаю изменения**")||turn.answer.starts_with("**Решение по плану**"){
                    if let Ok(summary)=plan_ui::summary(memo){turn.answer=summary;}
                }
            }
        }
        if self.pending.is_none(){
            self.proposal=self.history.last().and_then(|t|t.plan.as_ref())
                .filter(|memo|memo.decision==Some(PlanDecision::Pending))
                .and_then(|memo|Proposal::restore(memo).ok());
        }
    }
    fn turn_label(&self, draft:&Draft, command:Command) -> String {
        if let Command::Resume(id)=command {
            if let Some(card)=self.orders.iter().find(|c|c.id==id) {
                return card.request.title.clone();
            }
        }
        draft.caption()
    }
    fn waiting_label(&self) -> String {
        let elapsed=self.job.as_ref().map_or(0,|j|j.started.elapsed().as_secs());
        let stage=if self.job.as_ref().is_some_and(|j|j.command==Command::Send) && !self.status.is_empty(){
            self.status.as_str()
        }else{"Жду ответ"};
        format!("{stage} · {}",crate::dictation::clock(elapsed))
    }
    fn pending_turn(&self) -> Option<Turn> {
        self.pending.as_ref().map(|q| Turn {
            meta: Meta::default(),
            plan:None,
            question: q.text.clone(),
            caption: self.job.as_ref().map_or_else(||q.caption(),|j| self.turn_label(q,j.command)),
            answer: if self.partial.is_empty() {
                self.waiting_label()
            } else {
                crate::proposal::visible_text(&self.partial).into()
            },
        })
    }
}
impl Views {
    fn select_archive(&self,env:&mut JNIEnv,s:&mut Assistant)->Result<bool>{
        let flags = self.options.iter().map(|c|checked(env,&c.check)).collect::<Result<Vec<_>>>()?;
        if let Some(bundle)=s.draft.file.as_mut().and_then(|d|Arc::make_mut(d).archive.as_mut()){
            let mut extras=flags.into_iter();
            let selected:Vec<_>=bundle.files.iter().map(|f|f.source.is_some()||extras.next().unwrap_or(false)).collect();
            if selected!=bundle.selected {
                if let Err(msg)=bundle.choose(selected){
                    s.status=msg.into();
                    return Ok(false);
                }
                s.scope.file=None;
            }
        }
        Ok(true)
    }
    fn capture_choices(&mut self, env: &mut JNIEnv) -> Result<()> {
        for choice in &self.options {
            self.picked.retain(|x| x.key != choice.item.key);
            if checked(env, &choice.check)? {
                self.picked.push(choice.item.clone());
            }
        }
        Ok(())
    }
    fn capture(&self, env: &mut JNIEnv, s: &mut Assistant) -> Result<()> {
        s.draft.text = text(env, &self.draft)?;
        Ok(())
    }
    fn replace(&self, env: &mut JNIEnv, s: &Assistant) -> Result<()> {
        set_text(env, self.draft.as_obj(), &s.draft.text)?;
        int(
            env,
            self.draft.as_obj(),
            "setSelection",
            s.draft.text.encode_utf16().count() as i32,
        )
    }
    fn render(&self, env: &mut JNIEnv, a: &JObject, s: &Assistant) -> Result<()> {
        use Command::*;
        let root = self.root.as_obj();
        let first_list = s.booting.is_some() && s.catalog.entries.is_empty();
        let busy = s.job.is_some() || s.voice.open() || first_list || s.selection.is_some();
        s.voice
            .render(env, a, root, self.panel == Panel::Settings)?;
        let login = s.job.as_ref().is_some_and(|j| j.command == Login);
        let ready = !s.catalog.entries.is_empty() && s.active;
        let empty = s.history.is_empty() && s.pending.is_none();
        let feed = self.panel == Panel::Feed;
        for (button,_) in &self.decisions{
            set_bool(env,button.as_obj(),"setEnabled",feed && !busy && s.reader.is_none())?;
        }
        let height=if self.space.height==0{700}else{self.space.height};
        let composing=feed && s.active && !s.voice.open() && !login;
        let typing=composing && self.space.keyboard;
        let short=composing && height<360;
        let tiny=composing && height<260;
        let draft_lines=if short {1}else if height<400{2}else if height<475{3}else{4};
        int(env,self.draft.as_obj(),"setMaxLines",draft_lines)?;
        let settings = self.panel == Panel::Settings;
        let review_title = format!(
            "Проверить план · {}",
            s.proposal.as_ref().map_or(0, |p| p.changes.len())
        );
        let archive = s.draft.file.as_ref().and_then(|d| d.archive.as_ref());
        let import_label=format!("Добавить задачи · {}",s.batch.as_ref().map_or(0,|b|b.to_add()));
        let action = match self.panel {
            Panel::MapImport=>"Подобрать поля с ИИ",
            Panel::Consent(true)=>"Разрешить и продолжить",
            Panel::Consent(false)=>"Разрешить в этом чате",
            Panel::Detail(i) if !s.orders[i].finished && !busy => "Продолжить",
            Panel::ConfirmDelete(_) if !busy => "Удалить",
            Panel::Existing(i) if !busy => if s.orders[i].finished { "Открыть ответ" } else { "Открыть поручение" },
            Panel::MissingFile if !busy => if s.last_json {"Подключить последний JSON"}else{"Выбрать файл"},
            Panel::ConfirmAnalysis if busy => "",
            Panel::ConfirmAnalysis if s.prepared.as_ref().is_some_and(|p| p.overview.is_some()) => {
                if ready {
                    "Объяснить с ИИ · 1 запрос"
                } else {
                    ""
                }
            }
            Panel::ConfirmAnalysis => "Отправить все части",
            Panel::Feed
                if s.job
                    .as_ref()
                    .is_some_and(|j| j.checkpoint.load(Ordering::Acquire)) =>
            {
                "Пауза"
            }
            Panel::ConfirmImport if s.batch.as_ref().is_some_and(|b|b.previous_import().is_some())=>"Показать итог в чате",
            Panel::ConfirmImport if s.batch.as_ref().is_some_and(|b|b.to_add()==0)=>"Закрыть",
            Panel::ConfirmImport => &import_label,
            Panel::ConfirmExport => "Сохранить строки в TXT",
            Panel::Feed
                if s.job.as_ref().is_some_and(|j| {
                    matches!(
                        j.command,
                        Send | Import | Overview | Estimate | Analyze | ExportJson | ExportTxt
                    )
                }) =>
            {
                if s.job.as_ref().is_some_and(|j|j.cancel.load(Ordering::Acquire)) {""}else{"Остановить"}
            }
            Panel::Review => "Применить выбранное",
            Panel::Undo(_,_)=>"Отменить выбранный план",
            Panel::Models if s.booting.is_none() => "Обновить список моделей",
            Panel::Feed if s.proposal.is_some() && !busy => review_title.as_str(),
            Panel::Feed if ready && !busy && s.reader.is_none() && s.next_step()=>"Продолжить поручение",
            Panel::ConfirmClear => "Начать новый чат",
            Panel::ConfirmLogout => "Выйти из ChatGPT",
            Panel::Attach | Panel::Archive => "Готово",
            Panel::Feed if login => "Отменить вход",
            Panel::Feed if !busy && s.active && !ready => "Повторить загрузку моделей",
            _ => "",
        };
        for (id, yes) in [
            ("chat_heading_bar", !tiny),
            ("chat_feed", feed),
            (
                "chat_last_json",
                feed && s.active && !typing && !short
                    && !busy
                    && s.last_json
                    && s.reader.is_none()
                    && s.draft.file.is_none(),
            ),
            (
                "chat_orders",
                feed && !busy && s.active && s.reader.is_none(),
            ),
            (
                "chat_forget_order",
                matches!(self.panel, Panel::Detail(_)) && !busy,
            ),
            (
                "chat_save_txt",
                self.panel == Panel::ConfirmAnalysis
                    && !busy
                    && s.prepared.as_ref().is_some_and(|p| p.overview.is_some()),
            ),
            (
                "chat_full_json",
                self.panel == Panel::ConfirmExport && !busy,
            ),
            ("chat_reject", self.panel == Panel::Review),
            (
                "chat_db_tools",
                self.panel==Panel::Archive && !busy
                    && s.reader.is_none()
                    && s.draft
                        .file
                        .as_ref()
                        .is_some_and(|d| d.tables().next().is_some()),
            ),
            ("chat_contents", archive.is_some() && !tiny),
            ("chat_file_section", s.draft.file.is_some()),
            ("chat_file_bar", s.draft.file.is_some()),
            ("chat_panel", !feed),
            ("plan_picker", self.panel==Panel::Attach),
            ("chat_welcome", empty),
            ("chat_login", !s.active && !busy),
            ("chat_privacy", !s.active && !busy),
            ("chat_starters", ready && !busy && s.draft.text.is_empty()),
            ("chat_intro", !busy),
            ("chat_clear", feed && s.active && !busy),
            ("chat_more", feed && !busy),
            ("chat_usage", settings && s.active),
            ("chat_logout", settings && s.active),
            ("chat_access", (settings || self.panel==Panel::Attach) && s.active && !busy),
            ("chat_manual",matches!(self.panel,Panel::Consent(_))&&!busy),
            ("chat_without", self.panel==Panel::MissingFile && !busy),
            ("chat_forget_json", settings && s.last_json && s.active && !busy),
            ("chat_fresh", matches!(self.panel, Panel::Existing(_)) && !busy),
            ("chat_action", !action.is_empty() && !(typing && !busy)),
            ("chat_status", !s.status.is_empty()),
            (
                "chat_composer",
                feed && s.active && !login && !s.voice.open(),
            ),
            ("chat_slot", !tiny || !s.draft.items.is_empty() || s.scope.planner.is_some()),
            ("chat_attached", s.has_context || !s.draft.items.is_empty() || s.scope.planner.is_some()),
            ("chat_remove", !s.draft.items.is_empty() || s.scope.planner.is_some()),
            ("chat_add",!tiny),
            ("chat_camera",!tiny),
            ("chat_mic",!tiny),
        ] {
            let v = view(env, a, root, id)?;
            visible(env, &v, yes)?;
        }
        let with_file = s.draft.file.is_some();
        let receipt=s.transferred.as_ref().filter(|_|with_file);
        let outcome=receipt.map(|r|format!("Добавлено {} · совпадений {} · пропущено {}. Итог доступен в меню файла.",r.added,r.existing,r.skipped));
        let database=archive.is_some_and(|bundle|bundle.database);
        for (id, plain, document, table) in [
            ("chat_plan", "Спланировать день", "План по документу", "Перенести и спланировать"),
            ("chat_gap", "Перенести задачу", "Краткий пересказ", "Что есть в базе?"),
            ("chat_steps", "Создать задачу", "Извлечь задачи", "Сверить с моим планом"),
        ] {
            let btn = view(env, a, root, id)?;
            button_text(env, &btn, if database {table} else if with_file { document } else { plain })?;
        }
        let title = if !feed {
            "Ассистент".into()
        } else if let Some((_, name)) = s.catalog.current() {
            format!("{name}  ⌄")
        } else {
            "Ассистент".into()
        };
        for (id, value) in [
            ("chat_model", title),
            ("chat_import", if s.transferred.is_some() { "Итог переноса" } else { "Импорт задач" }.into()),
            ("chat_contents",if database {"Файл  ⌄"}else{"Состав"}.into()),
            ("chat_action", action.into()),
            ("chat_access",if s.scope.planner.is_some() {"Отключить поиск по плану"}else{"Разрешить агенту искать в плане"}.into()),
            (
                "chat_preview",
                if s.scope.planner.is_some() {
                    if s.draft.items.is_empty(){"План открыт".into()}else{format!("План открыт · {}",s.draft.items.len())}
                } else if s.draft.items.is_empty() {
                    "План и заметки".into()
                } else {
                    format!("План · {}",s.draft.items.len())
                },
            ),
        ] {
            let v = view(env, a, root, id)?;
            button_text(env, &v, &value)?;
            if id=="chat_preview"{
                let summary=if s.draft.items.is_empty(){value}else{format!("План и заметки. Выбрано {}",s.draft.items.len())};
                let desc=env.new_string(summary)?;
                env.call_method(&v,"setContentDescription","(Ljava/lang/CharSequence;)V",&[JValue::Object(&desc)])?;
            }
        }
        for (id, enabled) in [
            (
                "chat_send",
                ready
                    && !busy
                    && s.reader.is_none()
                    && archive.is_none_or(|a| a.selected.contains(&true)),
            ),
            ("chat_analyze", ready && !busy),
            ("chat_contents", !busy && s.reader.is_none()),
            ("chat_add", !busy && s.reader.is_none()),
            ("chat_camera", !busy && s.reader.is_none()),
            ("chat_preview", !busy),
            ("chat_mic", !busy && s.reader.is_none()),
            ("chat_model", feed && ready && !busy),
        ] {
            let v = view(env, a, root, id)?;
            set_bool(env, &v, "setEnabled", enabled)?;
            if id != "chat_model" {
                env.call_method(
                    &v,
                    "setAlpha",
                    "(F)V",
                    &[JValue::Float(if enabled { 1.0 } else { 0.45 })],
                )?;
            }
        }
        let info = if s.pending.is_some() && s.job.as_ref().is_some_and(|job|job.command==Command::Send && !job.cancel.load(Ordering::Acquire)){
            ""
        } else if first_list && s.active {
            "Получаю список моделей…"
        } else if s.reader.is_some() {
            "Читаю файл…"
        } else if !s.active && !s.draft.text.is_empty() && s.status.is_empty() {
            "Текст в черновике. Войди в ChatGPT, чтобы проверить и отправить."
        } else if !s.active && s.draft.file.is_some() && s.status.is_empty() {
            "Файл выбран. Перед отправкой войди в ChatGPT."
        } else {
            &s.status
        };
        let status = view(env, a, root, "chat_status")?;
        int(env,&status,"setMaxLines",if short {1}else if typing {2}else{10})?;
        visible(env, &status, !info.is_empty() && !tiny)?;
        set_text(env, &status, info)?;
        if let Some(doc) = &s.draft.file {
            let name=view(env,a,root,"chat_filename")?;
            int(env,&name,"setMaxLines",if short||typing{1}else{2})?;
            dawn::field(
                env,
                a,
                root,
                "chat_filename",
                &match &doc.archive {
                    Some(_) if short || typing => doc.label.clone(),
                    Some(_) if doc.is_export() => {
                        format!("JSON · таблиц {}\n{}", doc.tables().count(), doc.label)
                    }
                    Some(arc) => format!("{}\n{}", arc.summary(), doc.label),
                    None => format!("В OpenAI · {}", doc.label),
                },
            )?;
        }
        dawn::field(
            env,
            a,
            root,
            "chat_greeting",
            if login {
                "Вход в ChatGPT"
            } else if let Some(r)=receipt {
                if r.in_trash {"Задачи в корзине"} else {"Перенос завершён"}
            } else if s.active && s.draft.file.as_ref().is_some_and(|f| f.captured) {
                "При отправке OpenAI получит проверенный снимок без метаданных."
            } else if s.active && with_file {
                "Что сделать с файлом?"
            } else if s.active {
                "Что спланируем?"
            } else {
                "Ассистент DayVector"
            },
        )?;
        dawn::field(
            env,
            a,
            root,
            "chat_intro",
            if let Some(outcome)=&outcome {
                outcome
            } else if s.active && archive.is_some_and(|a| a.database) {
                "Попроси сверить или перенести задачи. Сначала покажу изменения."
            } else if s.active && archive.is_some_and(|a|a.is_video()) {
                "OpenAI увидит только отмеченные кадры. Видео и звук останутся на устройстве."
            } else if s.active && archive.is_some() {
                "Открой «Состав», чтобы выбрать данные для OpenAI."
            } else if s.active && with_file {
                "При отправке OpenAI получит весь файл, включая метаданные."
            } else if s.active {
                "Могу найти дела и свободное время, сверить файл с планом и подготовить изменения. Перед записью спрошу подтверждение."
            } else {
                "Обсуди день с ChatGPT. Планы и заметки отправляются только по твоему выбору."
            },
        )?;
        Ok(())
    }
    fn messages(&mut self, env: &mut JNIEnv, a: &JObject, s: &Assistant) -> Result<()> {
        let list = view(env, a, self.root.as_obj(), "chat_messages")?;
        env.call_method(&list, "removeAllViews", "()V", &[])?;
        self.answer = None;
        self.wait_second=None;
        self.decisions.clear();
        self.scroll = None;
        self.follow = None;
        let pending = s.pending_turn();
        for turn in s.history.iter().chain(pending.iter()) {
            env.with_local_frame(40, |env| -> Result<()> {
                let row = inflate(env, a, "chat_turn")?;
                let caption = view(env, a, &row, "chat_caption")?;
                visible(env, &caption, !turn.caption.is_empty())?;
                set_text(env, &caption, &turn.caption)?;
                dawn::field(env, a, &row, "chat_question", &turn.question)?;
                if turn.meta.receipt.is_some() || turn.plan.is_some(){
                    dawn::field(env,a,&row,"chat_author","DayVector")?;
                }
                if let Some(names)=turn.meta.sources.label(){
                    let label=view(env,a,&row,"chat_sources")?;
                    set_text(env,&label,&names)?;
                    visible(env,&label,true)?;
                }
                let answer = named_ref(env, a, &row, "chat_answer")?;
                chat_text::answer(env, answer.as_obj(), &turn.answer)?;
                if let Some((id,created))=turn.meta.receipt{
                    let button=named_ref(env,a,&row,"chat_decision")?;
                    button_text(env,button.as_obj(),"Открыть результат переноса")?;
                    visible(env,button.as_obj(),true)?;
                    self.decisions.push((button,Command::OpenReceipt(id,created)));
                }else if let Some(memo)=&turn.plan{
                    let current=s.proposal.as_ref().is_some_and(|p|p.id==memo.id());
                    if matches!(memo.decision,Some(PlanDecision::Accepted(_)|PlanDecision::Pending)) && !current {
                        let button=named_ref(env,a,&row,"chat_decision")?;
                        let text=if matches!(memo.decision,Some(PlanDecision::Accepted(_))){format!("{} · Посмотреть",memo.status())}else{memo.status()};
                        button_text(env,button.as_obj(),&text)?;
                        visible(env,button.as_obj(),true)?;
                        self.decisions.push((button,Command::Decision(memo.id())));
                    }else if !current{
                        let status=view(env,a,&row,"chat_decision_state")?;
                        set_text(env,&status,&memo.status())?;
                        visible(env,&status,true)?;
                    }
                }
                add(env, &list, &row)?;
                self.scroll = Some(env.new_global_ref(row)?);
                self.answer = Some(answer);
                Ok(())
            })?;
        }
        Ok(())
    }
    fn position(&mut self, env: &mut JNIEnv) -> Result<()> {
        if self.panel != Panel::Feed || self.answer.is_none() {
            return Ok(());
        }
        let feed = self.feed.clone();
        let viewport = env.call_method(&feed, "getHeight", "()I", &[])?.i()?;
        if viewport <= 0 {
            return Ok(());
        }
        let previous = std::mem::replace(&mut self.viewport, viewport);
        if previous > viewport && self.scroll.is_none() {
            // The IME or a growing composer took space from the transcript.
            // Preserve the bottom only if the reader was already there.
            let content = env
                .call_method(
                    &feed,
                    "getChildAt",
                    "(I)Landroid/view/View;",
                    &[JValue::Int(0)],
                )?
                .l()?;
            let height = env.call_method(content, "getHeight", "()I", &[])?.i()?;
            let y = env.call_method(&feed, "getScrollY", "()I", &[])?.i()?;
            if y + previous >= height - 1 {
                self.follow = None;
                env.call_method(
                    &feed,
                    "scrollTo",
                    "(II)V",
                    &[JValue::Int(0), JValue::Int(height)],
                )?;
            }
        }
        // Follow until the new question is visible. Never move the reader past
        // the beginning of a long answer or override manual scrolling.
        let Some(row) = self.scroll.as_ref() else {
            if self.dirty {
                self.dirty = false;
                if let Some((old, target)) = self.follow.take() {
                    if env.call_method(&feed, "getScrollY", "()I", &[])?.i()? == old {
                        self.scroll_toward(env, feed.as_obj(), target)?;
                    }
                }
            }
            return Ok(());
        };
        let height = env.call_method(row, "getHeight", "()I", &[])?.i()?;
        if height == 0 {
            return Ok(());
        }
        let top = env.call_method(row, "getTop", "()I", &[])?.i()?;

        let offset = if let Some(answer) = &self.answer {
            let y = env.call_method(answer, "getTop", "()I", &[])?.i()?;
            (y - viewport / 2).max(0)
        } else {
            0
        };
        self.scroll = None;
        self.scroll_toward(env, feed.as_obj(), top + offset)
    }
    fn scroll_toward(&mut self, env: &mut JNIEnv, feed: &JObject, target: i32) -> Result<()> {
        env.call_method(
            feed,
            "scrollTo",
            "(II)V",
            &[JValue::Int(0), JValue::Int(target)],
        )?;
        let y = env.call_method(feed, "getScrollY", "()I", &[])?.i()?;
        self.follow = (y < target).then_some((y, target));
        Ok(())
    }
}
impl Ui {
    pub(super) fn build_chat(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
        store: &Store,
    ) -> Result<()> {
        use Command::*;
        self.chat.has_context = has_context(store, self.chat.day).unwrap_or(true);
        self.chat.refresh_decisions(store);
        if let Some(last)=self.chat.transferred.take() {
            self.chat.transferred=store.import_receipt(last.id)?.filter(|v| v.created==last.created);
            if self.chat.transferred.as_ref()!=Some(&last){self.chat.status.clear();}
        }
        self.chat.voice.dir = self.private_dir.join("whisper-tiny");
        self.chat.voice.giga_dir = self.private_dir.join("gigaam-v3");
        for (id, c) in [
            ("chat_mic", Mic),
            ("voice_giga", Giga),
            ("voice_external", External),
            ("voice_whisper", Whisper),
            ("chat_forget_giga", ForgetGiga),
            ("voice_cancel", VoiceCancel),
            ("voice_done", VoiceDone),
            ("chat_forget_voice", ForgetVoice),
            ("chat_analyze", Estimate),
            ("chat_import", Import),
            ("chat_overview", Overview),
            ("chat_save_txt", SaveText),
            ("chat_orders", Orders),
            ("chat_last_json", LastJson),
            ("chat_forget_order", Forget),
            ("chat_export", ExportMenu),
            ("chat_full_json", ExportJson),
            ("chat_contents", Contents),
            ("chat_unfile", Unfile),
            ("chat_reject", Reject),
            ("chat_login", Login),
            ("chat_model", Model),
            ("chat_back", Back),
            ("chat_more", More),
            ("chat_access", Access),
            ("chat_manual", Manual),
            ("chat_without", SendWithout),
            ("chat_forget_json", ForgetJson),
            ("chat_fresh", FreshAnalysis),
            ("chat_action", Action),
            ("chat_preview", Add),
            ("chat_remove", Remove),
            ("chat_add", Files),
            ("chat_camera", Camera),
            ("chat_clear", Clear),
            ("chat_send", Send),
            ("chat_logout", Logout),
            ("chat_usage", Usage),
            ("chat_plan", Plan),
            ("chat_gap", Gap),
            ("chat_steps", Steps),
        ] {
            self.bind(env, a, root, id, super::Action::Chat(c))?;
        }
        let s = &mut self.chat;
        s.boot(env, &self.private_dir);
        for (name,section) in chat_choices::SECTIONS {
            let button=named_ref(env,a,root,name)?;
            self.clicks.push(Click{button,action:super::Action::Chat(FilterContext(Some(section),false))});
        }
        for (name,clear) in [("plan_search",false),("plan_clear",true)]{
            let button=named_ref(env,a,root,name)?;
            self.clicks.push(Click{button,action:super::Action::Chat(FilterContext(None,clear))});
        }
        let mut v = Views {
            choices:Default::default(),
            space: Default::default(),
            root: env.new_global_ref(root)?,
            draft: named_ref(env, a, root, "chat_draft")?,
            feed: named_ref(env, a, root, "chat_feed")?,
            viewport: 0,
            panel: Panel::Feed,
            choice_page: 0,
            picked: vec![],
            options: Vec::new(),
            review: Vec::new(),
            decisions: Vec::new(),
            follow: None,
            dirty: false,
            scroll: None,
            answer: None,
            wait_second: None,
        };
        v.replace(env, s)?;
        v.messages(env, a, s)?;
        v.render(env, a, s)?;
        self.chat_views = Some(v);
        if self.chat.waiting.is_some() {return self.panel(env,a,store,Panel::Consent(true));}
        if self.chat.batch.is_some() {return self.panel(env,a,store,Panel::ConfirmImport);}
        Ok(())
    }
    fn panel(&mut self, env: &mut JNIEnv, a: &JObject, store: &Store, panel: Panel) -> Result<()> {
        let Some(v) = &mut self.chat_views else {
            return Ok(());
        };
        let s = &mut self.chat;
        if panel==Panel::Feed && matches!(v.panel,Panel::Review|Panel::Undo(..)) {
            s.has_context=has_context(store,s.day).unwrap_or(true);
            s.refresh_decisions(store);
            v.messages(env,a,s)?;
        }
        if panel != Panel::Consent(true) {s.waiting=None;}
        if panel != Panel::ConfirmImport {
            s.batch = None;
        }
        s.matching_resume = match (v.panel,panel) {
            (Panel::Existing(i),Panel::Detail(j)) if i==j => Some(s.orders[i].id),
            (Panel::Detail(_),Panel::ConfirmDelete(_)) | (Panel::ConfirmDelete(_),Panel::Detail(_)) => s.matching_resume,
            _=>None,
        };
        if !matches!(panel, Panel::ConfirmAnalysis | Panel::Existing(_)) {
            s.prepared = None;
        }
        let root = v.root.as_obj();
        dawn::hide_keyboard(env, a)?;
        env.call_method(root, "requestFocus", "()Z", &[])?;
        if panel != Panel::Attach || v.panel != Panel::Attach {
            v.choice_page = 0;
            v.picked.clear();
            v.choices=Default::default();
            if v.panel==Panel::Attach {
                dawn::field(env,a,root,"plan_query","")?;
            }
            if panel == Panel::Attach {
                match attachments(store,s.day){
                    Ok(list)=>v.choices.list=list,
                    Err(_)=>{s.status="Не удалось прочитать записи.".into();return v.render(env,a,s);}
                }
                v.picked=s.draft.items.iter().filter(|item|v.choices.list.contains(item)).cloned().collect();
                if v.picked.len()!=s.draft.items.len(){s.status="Часть записей изменилась. Выбери их заново.".into();}
            }
        }
        v.options.clear();
        v.review.clear();
        self.clicks.retain(|b| {
            !matches!(
                b.action,
                Action::Chat(
                    Command::ChoicePage(_)
                        | Command::Select(_)
                        | Command::Expand(_)
                        | Command::Detail(_)
                )
            )
        });
        let list = view(env, a, root, "chat_options")?;
        env.call_method(&list, "removeAllViews", "()V", &[])?;
        let empty_hint = concat!(
            "Добавь дело ",
            "или включи «Использовать в контексте ИИ» у записи в базе."
        );
        let privacy=concat!("OpenAI получит вопрос, выбранные вложения и до четырёх последних пар реплик. ",
            "Таблицы SQLite доступны до снятия вложения. Остальные вложения разовые. Содержание может остаться в ответах.\n\n",
            "До 20 пар реплик хранятся на устройстве в зашифрованном виде. Длинные диалоги сокращаются. «Новый чат» удаляет историю. После перезапуска файлы подключаются отдельно. Изменения плана требуют выбора и подтверждения. В чат передаётся статус решения. Для отмены открой итог под ответом.");
        let mut info;
        let body = match panel {
            Panel::MapImport=>("Нужно распознать столбцы","Не удалось автоматически определить задачи. Агент может проверить названия столбцов и выбрать данные для переноса.\n\nВ OpenAI уйдут вопрос, выбранные вложения, структура таблиц и результаты запросов. Показать итог и добавить задачи можно будет только после проверки."),
            Panel::Consent(resume)=>{
                let prompt=if resume {"Агенту нужен план для следующего шага. Он продолжит поручение с выбранными вложениями.\n\n"}else{""};
                info=format!("{prompt}OpenAI сможет получить найденные задачи, сроки и расписание. По запросу доступны описания, чек-листы, подзадачи, проекты, теги и фрагменты заметок «Для ИИ».\n\nИзменения требуют подтверждения. Доступ действует в этом чате до перезапуска приложения. Чтобы отключить его раньше, нажми × у «План открыт».");
                ("Разрешить поиск по плану?",info.as_str())
            }
            Panel::ConfirmImport=>{
                let batch=s.batch.as_deref();
                let title=if batch.is_some_and(|b|b.previous_import().is_some()){
                    "Перенос найден"
                }else if batch.is_some_and(|b|b.to_add()==0){
                    "Новых задач нет"
                }else{"Перенести задачи?"};
                (title,batch.map_or("",|b|b.preview.as_str()))
            }
            Panel::Orders=>{
                for (i,card) in s.orders.iter().enumerate(){
                    env.with_local_frame(20,|env|->Result<()>{
                        let b=inflate(env,a,"chat_model")?;
                        let title=card.request.title.lines().next().unwrap_or("SQLite");
                        let excerpt=card.request.question.split_whitespace().collect::<Vec<_>>().join(" ");
                        let short=if excerpt.chars().count()>47{format!("{}…",excerpt.chars().take(46).collect::<String>())}else{excerpt};
                        let date=time::short_date(card.request.created_at())?;
                        button_text(env,&b,&format!("{}\n{date}\n{title}\n{short}",card.status()))?;
                        add(env,&list,&b)?;
                        self.clicks.push(Click{button:env.new_global_ref(b)?,action:Action::Chat(Command::Detail(i))});
                        Ok(())
                    })?;
                }
                ("Поручения",if s.orders.is_empty(){"Здесь появятся разборы SQLite. Прикрепи базу или ZIP, открой меню «Файл» и выбери обзор или разбор всех строк."}else{"Нажми на поручение, чтобы продолжить разбор или открыть результат."})
            }
            Panel::Detail(i)=>{
                let card=&s.orders[i];
                info=format!("{}\n{}",time::short_date(card.request.created_at())?,card.details());
                if card.finished{info.push_str("\n\n");info.push_str(&s.report);}
                (if card.finished{"Результат"}else{"Продолжить разбор?"},info.as_str())
            }
            Panel::ConfirmDelete(i)=>{
                info=format!("{}\n\nСохранённые части и результат исчезнут из поручений. Сообщения в чате и исходный файл останутся.",s.orders[i].request.title);
                ("Удалить поручение?",info.as_str())
            }
            Panel::ConfirmExport=>{
                let count=s.draft.file.as_ref().map_or(0,|d|d.tables().count());
                info=format!("Доступно таблиц {count}. Файл останется в Загрузки/DayVector без шифрования. В OpenAI ничего не отправляется.\n\nTXT для чтения и поиска\nВсе строки доступных таблиц. Скрытые поля и двоичные данные исключены.\n\nJSON для переноса данных\nВсе обычные столбцы, включая двоичные данные и скрытые поля. Может содержать пароли. После сохранения подключу JSON к чату. При отправке вопроса OpenAI получит структуру и результаты запросов без скрытых полей.");
                if let Some(b)=s.draft.file.as_ref().and_then(|d|d.archive.as_ref()){info.push_str(&format!("\n{}",b.skipped));}
                ("Сохранить в файл",info.as_str())
            }
            Panel::Existing(i)=>{
                let card=&s.orders[i];
                let request=&card.request;
                let tip=if card.finished {"Можно открыть ответ без нового запроса к ИИ."}else{"Проверь оставшийся объём и продолжи с сохранённого места."};
                info=format!("{}\n{} · {}\n\nДанные для разбора и вопрос совпадают. {tip}\n\n{}",card.status(),time::short_date(request.created_at())?,request.model,request.question);
                ("Такой разбор уже есть",info.as_str())
            }
            Panel::ConfirmAnalysis if s.prepared.as_ref().is_some_and(|p|p.overview.is_some())=>{
                let report=s.prepared.as_ref().and_then(|p|p.overview.as_deref()).unwrap_or_default();
                let question=if s.draft.text.trim().is_empty(){OVERVIEW_DEFAULT}else{s.draft.text.trim()};
                info=format!("Готово на телефоне. В OpenAI уйдут только этот отчёт и вопрос, если нажмёшь «Объяснить с ИИ». TXT сохраняется без шифрования в Загрузки/DayVector.\n\n{report}");
                if let Some(b)=s.draft.file.as_ref().and_then(|d|d.archive.as_ref()){info.push_str(&format!("\n{}",b.skipped));}
                info.push_str(&format!("\n\nВопрос к ИИ\n{question}"));
                ("Обзор базы",info.as_str())
            }
            Panel::ConfirmAnalysis=>{
                let size=s.prepared.as_ref().map(|p|p.size).unwrap_or_default();
                info=format!("Строк {} · частей {} · около {} КиБ данных.\n\nВ OpenAI уйдут вопрос и все строки доступных таблиц по частям. Скрытые поля и двоичные данные исключены. В тексте могут быть личные данные. Другие вложения не отправляются.\n\nМинимум обращений к модели — {}. Это расходует лимит подписки. Чат можно свернуть. Для продолжения сохраним вопрос и части на телефоне в зашифрованном виде. После разбора останутся вопрос и итог до удаления поручения или выхода из аккаунта. Для выгрузки таблиц открой «Файл» → «Сохранить JSON или TXT».",size.rows,size.parts,size.bytes.div_ceil(1024),size.requests());
                if let Some(b)=s.draft.file.as_ref().and_then(|d|d.archive.as_ref()){info.push_str(&format!("\n{}",b.skipped));}
                ("Разобрать все строки?",info.as_str())
            }
            Panel::Undo(id,mask)=>{
                info=plan_ui::undo_info(&s.history,id,mask);
                ("Сохранённые изменения",info.as_str())
            }
            Panel::Review=>{
                if let Some(plan)=&s.proposal{
                    for line in &plan.labels{
                        env.with_local_frame(32,|env|->Result<()>{
                            let row=inflate(env,a,"chat_choice")?;
                            let check=named_ref(env,a,&row,"chat_check")?;
                            set_text(env,check.as_obj(),line)?;
                            let toggle=view(env,a,&row,"chat_expand")?;
                            visible(env,&toggle,false)?;
                            add(env,&list,&row)?;
                            v.review.push(check);
                            Ok(())
                        })?;
                    }
                }
                ("Изменения","Отметь нужные пункты. Время местное. Срок и время в расписании меняются отдельно.")
            }
            Panel::Feed=>("",""),
            Panel::Models=>{
                for(i,(_,name)) in s.catalog.entries.iter().enumerate(){
                    env.with_local_frame(20,|env|->Result<()>{
                        let b=inflate(env,a,"chat_model")?;
                        let label=if s.catalog.index()==i{format!("✓  {name}")}else{name.clone()};
                        button_text(env,&b,&label)?;
                        add(env,&list,&b)?;
                        self.clicks.push(Click{button:env.new_global_ref(b)?,action:Action::Chat(Command::Select(i))});
                        Ok(())
                    })?;
                }
                ("Выбери модель","Доступно по твоему плану ChatGPT. Смена модели сохранит переписку.")
            }
            Panel::MissingFile => {
                let source=if s.last_json {
                    "Можно подключить последний JSON из Загрузок или вернуться и выбрать другой файл через «+»."
                } else {
                    "Выбери файл на телефоне. Выгрузки DayVector ищи в папке Загрузки/DayVector."
                };
                info=format!("Сейчас к сообщению не прикреплён файл. Ассистент не видит содержимое телефона. {source}\n\nТекст останется в редакторе. Перед отправкой проверь название файла. Для переноса задач на телефоне выбери «Импорт».\n\n{}",s.draft.text.trim());
                ("Какой файл проверить?",info.as_str())
            }
            Panel::Settings => ("Настройки чата",privacy),
            Panel::ConfirmClear=>("Начать новый чат?","Сохранённая переписка удалится с устройства. Черновик и вложения исчезнут из чата. Задачи, записи и поручения останутся."),
            Panel::ConfirmLogout=>("Выйти из ChatGPT?","Переписка, черновик и все поручения удалятся. Для следующего разговора понадобится вход через браузер."),
            Panel::Archive|Panel::Attach=>{
                let mut items = Vec::new();
                let mut previews=Vec::new();
                let heading = if panel == Panel::Archive {
                    let Some(bundle)=s.draft.file.as_ref().and_then(|d| d.archive.as_ref()) else {return Ok(());};
                    for (file,&selected) in bundle.files.iter().zip(&bundle.selected) {
                        if file.source.is_some(){continue;}
                        previews.push(file.frame());
                        items.push((Item {key:String::new(),title:file.label.clone(),text:file.preview(),targets:vec![]},selected));
                    }
                    let note=if bundle.is_video() {
                        "Выбери кадры для OpenAI. Время примерное. Остальные события и звук не передаются."
                    } else if bundle.database {
                        "Агент сам выбирает нужные строки. При отправке вопроса OpenAI получит структуру доступных таблиц и результаты запросов. Крестик отключает базу. Дополнительные файлы отправляются целиком только при выборе."
                    } else {
                        "OpenAI получит отмеченные файлы целиком, включая метаданные. До 5 МБ, из них до 1 МБ текста."
                    };
                    info=format!("{note} {}",bundle.skipped);
                    if bundle.database {
                        info.push_str("\n\nДоступные таблицы");
                        for f in &bundle.files{
                            if f.source.is_some(){info.push_str("\n");info.push_str(&f.label);}
                        }
                        if !items.is_empty(){info.push_str("\n\nДругие файлы в архиве");}
                        "Данные файла"
                    } else if bundle.is_video() {"Кадры видео"} else {"Состав ZIP"}
                } else {
                    items=v.render_choices(env,a,&mut self.clicks)?;
                    info=if v.choices.list.is_empty(){empty_hint.into()}else{"В запрос попадут только отмеченные строки.".into()};
                    "К сообщению"
                };
                for (index,(item,selected)) in items.into_iter().enumerate() {
                    env.with_local_frame(32,|env|->Result<()>{
                        let row=inflate(env,a,"chat_choice")?;
                        if let Some(Some(bytes))=previews.get(index) {
                            let target=view(env,a,&row,"chat_frame")?;
                            super::super::video::preview(env,&target,bytes)?;
                            visible(env,&target,true)?;
                        }
                        let check=named_ref(env,a,&row,"chat_check")?;
                        let toggle=named_ref(env,a,&row,"chat_expand")?;
                        set_bool(env,check.as_obj(),"setChecked",selected)?;
                        let choice=Choice{item,check,toggle,expanded:false};
                        choice.display(env)?;
                        if env.call_method(choice.toggle.as_obj(),"getVisibility","()I",&[])?.i()?==0 {
                            self.clicks.push(Click{button:choice.toggle.clone(),action:Action::Chat(Command::Expand(v.options.len()))});
                        }
                        add(env,&list,&row)?;
                        v.options.push(choice);
                        Ok(())
                    })?;
                }
                (heading, info.as_str())
            }
        };
        dawn::field(env, a, root, "chat_heading", body.0)?;
        dawn::field(env, a, root, "chat_info", body.1)?;
        let scroll = view(env, a, root, "chat_panel")?;
        env.call_method(
            &scroll,
            "scrollTo",
            "(II)V",
            &[JValue::Int(0), JValue::Int(0)],
        )?;
        v.panel = panel;
        v.render(env, a, s)
    }
    pub(super) fn open_assignment(&mut self,env:&mut JNIEnv,a:&JObject,store:&Store)->Result<()> {
        self.push_page(env,a,store,Page::Chat)?;
        if self.chat.proposal.is_some() && self.chat.job.is_none() {
            self.panel(env,a,store,Panel::Review)?;
        }
        Ok(())
    }
    pub(super) fn chat_command(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &mut Store,
        c: Command,
    ) -> Result<()> {
        use Command::*;
        let Some(v) = &mut self.chat_views else {
            return Ok(());
        };
        let s = &mut self.chat;
        let path = self.private_dir.join("assistant.sealed");
        v.capture(env, s)?;
        if c == Mic && !s.voice.open() && s.voice.selected().is_none() {
            s.status = "Выбери модель для микрофона.".into();
            return self.panel(env, a, store, Panel::Settings);
        }
        if s.voice.open()
            || matches!(
                c,
                Mic | VoiceCancel
                    | VoiceDone
                    | ForgetVoice
                    | ForgetGiga
                    | Giga
                    | Whisper
                    | External
            )
        {
            if s.job.is_none() && s.reader.is_none() {
                s.voice.command(env, a, c, &mut s.status)?;
            }
            return v.render(env, a, s);
        }
        let requested_import = c == Send
            && s.draft
                .file
                .as_ref()
                .is_some_and(|d| d.tables().next().is_some())
            && planner_local_store::task_import::is_transfer(&s.draft.text);
        let c = match (c, v.panel) {
            (Action, Panel::Existing(i)) => Detail(i),
            (Action, Panel::MissingFile) => if s.last_json {LastJson}else{Files},
            _ if requested_import => Import,
            _ => c,
        };
        if c == Back {
            if let Panel::ConfirmDelete(i) = v.panel {
                return self.panel(env, a, store, Panel::Detail(i));
            }
            if matches!(v.panel, Panel::Detail(_)) {
                return self.panel(env, a, store, Panel::Orders);
            }
            if v.panel != Panel::Feed {
                return self.panel(env, a, store, Panel::Feed);
            }
            if self.history.is_empty() {
                env.call_method(a, "finish", "()V", &[])?;
                return Ok(());
            }
            return self.pop_page(env, a, store);
        }
        if let Some(job) = &s.job {
            if c == Action
                && matches!(
                    job.command,
                    Import | Overview | Estimate | Analyze | Resume(_) | ExportJson | ExportTxt
                )
            {
                job.cancel.store(true, Ordering::Release);
                s.status = "Завершаю текущие запросы…".into();
            }
            if c == Action && job.command == Send {
                if job.gate.claim() {
                    job.cancel.store(true,Ordering::Release);
                    s.status="Останавливаю ожидание…".into();
                }
            }
            if c == Action && job.command == Login {
                job.cancel.store(true, Ordering::Release);
                s.status = "Отменяю вход…".into();
            }
            return v.render(env, a, s);
        }
        s.status.clear();
        if v.panel==Panel::Archive && matches!(c,Import|ExportMenu|Overview|Estimate){
            if !v.select_archive(env,s)? {return v.render(env,a,s);}
            self.panel(env,a,store,Panel::Feed)?;
            return self.chat_command(env,a,store,c);
        }
        match c {
            Camera => {
                if s.reader.is_none() {
                    let replacing=s.draft.file.is_some();
                    dawn::hide_keyboard(env,a)?;
                    self.camera=Some(super::camera_ui::Screen::open(env,a,replacing)?);
                }
                return Ok(());
            }
            FreshAnalysis => {
                if matches!(v.panel, Panel::Existing(_)) {
                    return self.panel(env, a, store, Panel::ConfirmAnalysis);
                }
            }
            Orders => {
                dawn::hide_keyboard(env, a)?;
                s.begin(env, a, path, Orders, String::new());
            }
            Detail(i) => {
                if let Some(card) = s.orders.get(i) {
                    if card.finished {
                        s.begin(env, a, path, ReadOrder(i, card.id), String::new());
                    } else {
                        return self.panel(env, a, store, Panel::Detail(i));
                    }
                }
            }
            Forget => {
                if let Panel::Detail(i) = v.panel {
                    return self.panel(env, a, store, Panel::ConfirmDelete(i));
                }
            }
            ReadOrder(..) | Resume(_) | DeleteOrder(_) => {}
            Files => {
                dawn::hide_keyboard(env, a)?;
                match chat_file::pick(env, a) {
                    Ok(ticket) => s.selection = Some(ticket),
                    Err(_) => {
                        let _ = env.exception_clear();
                        s.status =
                            "Не удалось открыть выбор файла. Проверь системное приложение «Файлы»."
                                .into();
                    }
                }
            }
            ForgetJson => {
                let removed=std::fs::remove_file(path.with_file_name(LAST));
                if removed.as_ref().is_ok() || removed.is_err_and(|e| e.kind()==std::io::ErrorKind::NotFound) {
                    s.last_json=false;
                    s.status="Ссылка убрана. Сам файл остался в Загрузках.".into();
                }else{
                    s.status="Не удалось убрать ссылку. Повтори позже.".into();
                }
            }
            LastJson => {
                if s.draft.file.is_none() {
                    s.begin(env, a, path, LastJson, String::new());
                }
            }
            SaveText => {
                s.begin(env, a, path, SaveText, String::new());
            }
            CommitImport => {}
            Import | Overview | Estimate => {
                dawn::hide_keyboard(env, a)?;
                if c==Import {
                    if let Some(r)=s.transferred.clone(){
                        self.import=super::import_ui::Screen::report(r);
                        return self.push_page(env,a,store,Page::Import);
                    }
                    s.import_request=requested_import.then(||s.draft.text.clone());
                }
                s.prepared = None;
                s.begin(env, a, path, c, String::new());
            }
            ExportTxt | ExportJson => {
                if v.panel == Panel::ConfirmExport {
                    s.begin(env, a, path, c, String::new());
                    return self.panel(env, a, store, Panel::Feed);
                }
            }
            ExportMenu => return self.panel(env, a, store, Panel::ConfirmExport),
            Analyze => {}
            Contents => return self.panel(env, a, store, Panel::Archive),
            Unfile => {
                s.draft.file = None;
                s.scope.file=None;
                s.transferred=None;
                s.import_request=None;
            }
            Decision(id)=>{
                let Some(memo)=s.history.iter().filter_map(|t|t.plan.as_ref()).find(|m|m.id()==id) else{return Ok(())};
                match store.plan_decision(id){
                    Ok(PlanDecision::Pending)=>{
                        if let Ok(plan)=Proposal::restore(memo) {
                            s.proposal=Some(plan);
                            return self.panel(env,a,store,Panel::Review);
                        }
                    }
                    Ok(PlanDecision::Accepted(mask))=>{
                        return self.panel(env,a,store,Panel::Undo(id,mask))
                    }
                    _=>{}
                }
                s.status="План уже закрыт или недоступен.".into();
                s.refresh_decisions(store);
                v.messages(env,a,s)?;
                return v.render(env,a,s);
            }
            Reject => {
                if v.panel!=Panel::Review{return Ok(())}
                let Some(p)=&s.proposal else{return Ok(())};
                if store.reject_plan(p.id).is_err(){
                    s.status="Не удалось сохранить решение. Проверь план.".into();
                    return v.render(env,a,s)
                }
                s.proposal = None;
                s.status.clear();
                return self.panel(env, a, store, Panel::Feed);
            }
            Usage => {
                if browse(env, a, "https://chatgpt.com/settings/usage").is_ok() {
                    return Ok(());
                }
                let _ = env.exception_clear();
                s.status = "Нужен браузер.".into();
            }
            Access=>{
                if s.scope.planner.take().is_some(){
                    s.shared_notes=None;
                    s.status="Поиск по плану отключён.".into();
                    return self.panel(env,a,store,Panel::Feed);
                }
                return self.panel(env,a,store,Panel::Consent(false));
            }
            Manual=>return self.panel(env,a,store,Panel::Attach),
            OpenReceipt(id,created)=>{
                if let Some(r)=store.import_receipt(id)?.filter(|r|r.created==created){
                    self.import=super::import_ui::Screen::report(r);
                    return self.push_page(env,a,store,Page::Import)
                }
                s.status="Запись о переносе недоступна.".into();
            }
            More => return self.panel(env, a, store, Panel::Settings),
            Model => return self.panel(env, a, store, Panel::Models),
            Logout => return self.panel(env, a, store, Panel::ConfirmLogout),
            Clear => return self.panel(env, a, store, Panel::ConfirmClear),
            Add => return self.panel(env, a, store, Panel::Attach),
            Remove => {
                if s.scope.planner.take().is_some(){s.shared_notes=None;s.status="Поиск по плану отключён.".into();}
                s.draft.items.clear();
            }
            FilterContext(group,clear)=>{
                v.refresh_context(env,a,group,clear)?;
                return self.panel(env,a,store,Panel::Attach);
            }
            ChoicePage(offset) => {
                v.capture_choices(env)?;
                v.choice_page = offset;
                return self.panel(env, a, store, Panel::Attach);
            }
            Expand(i) => {
                if let Some(choice) = v.options.get_mut(i) {
                    choice.expanded = !choice.expanded;
                    choice.display(env)?;
                }
                return Ok(());
            }
            Select(i) => {
                if s.catalog.select(i) {
                    s.remember(env, &self.private_dir);
                }
                return self.panel(env, a, store, Panel::Feed);
            }
            Action => {
                match v.panel {
                    Panel::MapImport=>{self.panel(env,a,store,Panel::Feed)?;return self.chat_command(env,a,store,SendWithout);}
                    Panel::Consent(resume)=>{
                        s.scope.planner=Scope::fresh();
                        let waiting=s.waiting.take();
                        self.panel(env,a,store,Panel::Feed)?;
                        if resume && waiting.is_some() {
                            self.chat.waiting=waiting;
                            let result=self.chat_command(env,a,store,SendWithout);
                            self.chat.waiting=None;
                            return result;
                        }
                        return Ok(());
                    }
                    Panel::Detail(i) if !s.orders[i].finished => {
                        let card = &s.orders[i];
                        let question = card.request.question.clone();
                        let consume = s.matching_resume==Some(card.id) && s.draft.text.trim()==question;
                        if s.begin(env, a, path, Resume(card.id), String::new()) {
                            if consume {
                                s.draft.text.clear();
                                v.replace(env,s)?;
                            }
                            s.proposal = None;
                            s.pending = Some(Draft {
                                text: question,
                                ..Draft::default()
                            });
                            s.partial.clear();
                            v.messages(env, a, s)?;
                        }
                    }
                    Panel::ConfirmDelete(i) => {
                        s.report.clear();
                        s.begin(env, a, path, DeleteOrder(s.orders[i].id), String::new());
                    }
                    Panel::ConfirmImport => {
                        if s.batch.as_ref().is_some_and(|b|b.to_add()==0 && b.previous_import().is_none()){
                            s.import_request=None;
                            s.status="Совпадения уже есть в плане или корзине. Ничего не добавлено.".into();
                            return self.panel(env,a,store,Panel::Feed)
                        }
                        s.begin(env, a, path, CommitImport, String::new());
                    }
                    Panel::ConfirmExport => {
                        s.begin(env, a, path, ExportTxt, String::new());
                    }
                    Panel::ConfirmAnalysis => {
                        let mut question = s.draft.text.trim().to_string();
                        if question.is_empty() {
                            question = if s.prepared.as_ref().is_some_and(|p| p.overview.is_some())
                            {
                                OVERVIEW_DEFAULT
                            } else {
                                FULL_DEFAULT
                            }
                            .into();
                        }
                        if question.len() > 16000 {
                            s.status = "Сократи вопрос до 16 КБ.".into();
                        } else if s.begin(env, a, path, Analyze, question.clone()) {
                            s.proposal = None;
                            s.pending = Some(Draft {
                                text: question,
                                file: s.draft.file.take(),
                                items: vec![],
                            });
                            s.draft.text.clear();
                            s.partial.clear();
                            v.replace(env, s)?;
                            v.messages(env, a, s)?;
                        }
                    }
                    Panel::Undo(id,mask)=>{
                        match store.undo_plan(id,mask){
                            Ok(())=>{
                                if !s.history.last().and_then(|t|t.plan.as_ref()).is_some_and(|m|m.id()==id){
                                    s.status="План отменён.".into();
                                }
                            }
                            Err(e)=>{
                                let msg=e.to_string();
                                s.status=if msg.starts_with(|c:char|matches!(c,'А'..='я'|'Ё'|'ё')){msg}else{"Не удалось отменить изменения. План сохранён.".into()};
                                return v.render(env,a,s);
                            }
                        }
                    }
                    Panel::Review => {
                        if let Some(p) = &s.proposal {
                            match p.apply(env, &v.review, store) {
                                Ok(_) => {
                                    s.proposal = None;
                                    s.status.clear();
                                }
                                Err(e) => {
                                    s.status = e
                                        .downcast_ref::<jni::errors::Error>()
                                        .map(|_| "Не удалось прочитать выбор.".to_string())
                                        .unwrap_or_else(|| {
                                            let msg = e.to_string();
                                            if msg.starts_with(|c: char| {
                                                matches!(c, 'А'..='я' | 'Ё' | 'ё')
                                            }) {
                                                msg
                                            } else {
                                                "План не записан. Изменения отменены.".into()
                                            }
                                        });
                                    return v.render(env, a, s);
                                }
                            }
                        }
                    }
                    Panel::Feed if s.proposal.is_some() => {
                        return self.panel(env, a, store, Panel::Review)
                    }
                    Panel::Feed if s.next_step() => {
                        s.refresh_decisions(store);
                        if s.next_step() {
                            s.draft.text="Продолжи поручение".into();
                            v.replace(env,s)?;
                            return self.chat_command(env,a,store,Send);
                        }
                    }
                    Panel::ConfirmLogout => {
                        s.begin(env, a, path, Logout, String::new());
                    }
                    Panel::ConfirmClear => {
                        if let Err(msg) = clear_history(&path) {
                            s.status = msg.into();
                            return v.render(env, a, s);
                        }
                        s.history.clear();
                        s.scope=Scope::default();
                        s.shared_notes=None;
                        s.import_request=None;
                        s.transferred=None;
                        s.proposal = None;
                        s.draft = Draft::default();
                        v.replace(env, s)?;
                        v.messages(env, a, s)?;
                    }
                    Panel::Archive => {
                        if !v.select_archive(env,s)? {return v.render(env,a,s);}
                    }
                    Panel::Attach => {
                        v.capture_choices(env)?;
                        s.draft.items = std::mem::take(&mut v.picked);
                    }
                    Panel::Feed | Panel::Models => {
                        s.begin(env, a, path, Model, String::new());
                    }
                    _ => {}
                }
                return self.panel(env, a, store, Panel::Feed);
            }
            Plan | Gap | Steps => {
                let table=s.draft.file.as_deref().is_some_and(|doc|doc.tables().next().is_some());
                let prompt = match c {
                    Plan if table=>"Перенеси задачи из этой базы, затем найди для них время сегодня с учётом встреч и сроков.",
                    Gap if table=>"Проверь структуру базы. Какие задачи и связи можно перенести, что останется в файле?",
                    Steps if table=>"Сверь задачи из базы с моим планом. Найди возможные совпадения и важные пропуски. Пока ничего не меняй.",
                    Plan if s.draft.file.is_some()=>"Составь план дня по этому файлу. Предложи задачи с временем, уточни спорные даты.",
                    Gap if s.draft.file.is_some()=>"Кратко перескажи файл, выдели главное и важные даты.",
                    Steps if s.draft.file.is_some()=>"Извлеки из файла задачи. Предложи создать их, не выдумывай сроки.",
                    Plan => {
                        "Посмотри мой план на сегодня. Найди свободные промежутки и предложи расписание с учётом встреч и сроков. Оставь время на перерывы."
                    }
                    Gap => "Перенеси задачу ",
                    _ => "Создай задачу ",
                };
                if s.draft.text.trim().is_empty() {
                    s.draft.text = prompt.into();
                } else if !s.draft.text.starts_with(prompt) {
                    s.draft.text = format!("{prompt}\n{}", s.draft.text);
                }
                v.replace(env, s)?;
                dawn::focus(env, a, v.draft.as_obj())?;
            }
            Send | SendWithout => {
                s.scope.check_notes(store,&mut s.shared_notes);
                if s.waiting.is_some() && s.scope.planner.is_none(){
                    s.status="Доступ к плану изменился. Данные не отправлены.".into();
                    return v.render(env,a,s);
                }
                if c==Send && s.draft.file.is_none() && s.reader.is_none()
                    && s.selection.is_none() && crate::conversation::asks_for_source(&s.draft.text)
                {
                    return self.panel(env,a,store,Panel::MissingFile);
                }
                let current = if s.draft.items.is_empty() {
                    Ok(Vec::new())
                } else {
                    attachments(store, s.day)
                };
                match current
                    .map_err(|_| "Не удалось проверить вложения.")
                    .and_then(|items| s.draft.message(&items))
                {
                    Ok(msg) => {
                        let mut msg=msg;
                        if s.draft.file.as_ref().is_some_and(|d| d.tables().next().is_some()){
                            if let Some(r)=&s.transferred {
                                if let Some(now)=store.import_receipt(r.id)?.filter(|v|v.created==r.created){
                                    msg.push_str(&format!("\n\nИтог локального импорта прикреплённой базы в DayVector на момент операции. Добавлено {}, совпадений {}, пропущено {}. Групповая отмена в корзину {}. Эти числа не описывают последующие ручные правки. Не предлагай создать копии уже перенесённых дел.",now.added,now.existing,now.skipped,if now.in_trash{"выполнена"}else{"не выполнялась"}));
                                }
                            }
                        }
                        let Ok(msg) = plan_ui::prompt(&s.draft, &msg) else {
                            s.status = "Сократи список задач.".into();
                            return v.render(env, a, s);
                        };
                        if s.begin(env, a, path, Send, msg) {
                            s.proposal = None;
                            s.pending = Some(std::mem::take(&mut s.draft));
                            s.partial.clear();
                            v.replace(env, s)?;
                            dawn::hide_keyboard(env, a)?;
                            env.call_method(v.root.as_obj(), "requestFocus", "()Z", &[])?;
                            v.messages(env, a, s)?;
                        }
                    }
                    Err(msg) => {
                        s.status = msg.into();
                        if s.draft.text.trim().is_empty() {
                            dawn::focus(env, a, v.draft.as_obj())?;
                        }
                    }
                }
            }
            Login => {
                s.begin(env, a, path, Login, String::new());
            }
            Back | Mic | VoiceCancel | VoiceDone | ForgetVoice | ForgetGiga | Giga | Whisper
            | External => {}
        }
        if v.panel==Panel::MissingFile && matches!(c,LastJson|Files|SendWithout) {
            return self.panel(env,a,store,Panel::Feed);
        }
        v.render(env, a, s)
    }
    pub(super) fn poll_chat(&mut self, env: &mut JNIEnv, a: &JObject, store: &mut Store) -> Result<()> {
        if background::requested()
            && self.chat.pending.is_some()
            && self.chat_views.is_none()
            && self.card.is_none()
            && self.note.is_none()
            && self.picker.is_none()
        {
            self.push_page(env, a, store, Page::Chat)?;
        }
        if self.chat.pending.is_some() && self.chat_views.is_none() {
            // Keep the result unread until its chat is actually visible.
            return Ok(());
        }
        if self.chat.poll_boot(env, &self.private_dir) {
            if self.chat.restored && !self.chat.history.is_empty() {
                self.chat.refresh_decisions(store);
                if let Some(v) = self.chat_views.as_mut() {
                    v.messages(env, a, &self.chat)?;
                    self.chat.restored = false;
                    self.chat.recover = false;
                    let _ = std::fs::remove_file(self.private_dir.join(reply::FILE));
                    background::dismiss(env, a);
                }
            }
            if self
                .chat_views
                .as_ref()
                .is_some_and(|v| v.panel == Panel::Models)
            {
                self.panel(env, a, store, Panel::Models)?;
            } else if let Some(v) = self.chat_views.as_ref() {
                v.render(env, a, &self.chat)?;
            }
        }
        if let Some(v)=self.chat_views.as_ref().filter(|v|v.panel==Panel::Feed){
            for (button,command) in &v.decisions{
                if checked(env,button)?{
                    set_bool(env,button.as_obj(),"setChecked",false)?;
                    return self.chat_command(env,a,store,*command);
                }
            }
        }
        let views = &mut self.chat_views;
        if let Some(v) = views {
            v.measure(env,a,&self.chat)?;
            v.position(env)?;
        }
        let s = &mut self.chat;
        if let Some(v) = views {
            if s.voice
                .poll(env, a, v.root.as_obj(), &mut s.status, &mut s.draft.text)?
            {
                v.replace(env, s)?;
                v.render(env, a, s)?;
            }
        }
        if let Some(outcome) = s.selection.as_ref().and_then(|ticket| ticket.take(env,a)) {
            s.selection = None;
            match outcome {
                chat_file::Outcome::Cancelled => {}
                chat_file::Outcome::Selected(reader) => s.reader = Some(Rc::new(reader)),
                chat_file::Outcome::Unreadable => {
                    s.status = "Нет доступа к файлу. Выбери локальную копию в «Загрузках».".into();
                    if s.draft.file.is_some() {
                        s.status.push_str(" Остался прежний файл.");
                    }
                }
            }
            if let Some(v) = views {
                v.render(env, a, s)?;
            }
        }
        if let Some(result) = s.reader.as_ref().and_then(|r| r.poll()) {
            s.reader = None;
            match result {
                Ok(file) => {
                    s.status.clear();
                    let show = file.archive.as_ref().is_some_and(|b| {
                        !b.database
                            && (!b.selected.contains(&true)
                                || !b.skipped.is_empty()
                                || b.selected.contains(&false))
                    });
                    if let Some(db) = file.archive.as_ref().filter(|b| b.database) {
                        s.status = if db.skipped.is_empty() {
                            "Импорт на телефоне · Вопросы в OpenAI"
                                .into()
                        } else {
                            format!(
                                "OpenAI получит структуру и результаты запросов. {}",
                                db.skipped
                            )
                        };
                    }
                    s.draft.file = Some(Arc::new(file));
                    s.scope.file=None;
                    s.transferred=None;
                    s.import_request=None;
                    if show && s.active && views.as_ref().is_some_and(|v| v.panel == Panel::Feed) {
                        return self.panel(env, a, store, Panel::Archive);
                    }
                }
                Err(msg) => {
                    s.status = if s.draft.file.is_some() {
                        format!("{msg} Остался прежний файл.")
                    } else {
                        msg.into()
                    }
                }
            }
            if let Some(v) = views {
                v.render(env, a, s)?;
            }
        }
        let Some(job) = &s.job else { return Ok(()) };
        let before = s.partial.len();
        let mut changed = false;
        for update in job.deltas.try_iter() {
            if job.cancel.load(Ordering::Acquire) {
                continue;
            }
            changed |= update.display(&mut s.status,&mut s.partial);
        }
        if s.pending.is_some() && s.partial.is_empty() && !job.cancel.load(Ordering::Acquire) {
            if let Some(v)=views.as_mut().filter(|v|v.panel==Panel::Feed){
                let seconds=job.started.elapsed().as_secs();
                if changed || v.wait_second!=Some(seconds){
                    if let Some(answer)=&v.answer{
                        set_text(env,answer.as_obj(),&s.waiting_label())?;
                    }
                    v.wait_second=Some(seconds);
                }
            }
        }
        if changed {
            if let Some(v) = views.as_ref() {
                v.render(env, a, s)?;
            }
        }
        if !s.partial.is_empty() && (changed || before != s.partial.len()) {
            if let Some(answer) = views.as_mut().and_then(|v| {
                v.dirty = true;
                v.answer.as_ref()
            }) {
                set_text(
                    env,
                    answer.as_obj(),
                    crate::proposal::visible_text(&s.partial),
                )?;
            }
        }
        let result = match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return Ok(()),
            Err(_) => Err("Запрос прерван."),
            Ok(r) => r,
        };
        let proposal=job.proposal.get().cloned();
        let meta=job.meta;
        let cmd = job.command;
        let paused = job.cancel.load(Ordering::Acquire);
        let saved = job.checkpoint.load(Ordering::Acquire);
        if matches!(cmd, Command::Send | Command::Analyze | Command::Resume(_)) {
            background::dismiss(env, a);
            let _ = std::fs::remove_file(self.private_dir.join(reply::FILE));
        }
        s.job = None;
        s.status.clear();
        if let Some(v) = views {
            v.capture(env, s)?;
        }
        let mut reset = false;
        let unsaved = matches!(&result, Ok(Outcome::Unsaved(..)));
        match result {
            Ok(Outcome::Orders(cards)) => {
                s.orders = cards;
                s.report.clear();
                if views.is_some() {
                    return self.panel(env, a, store, Panel::Orders);
                }
            }
            Ok(Outcome::Report(i, text)) => {
                s.report = text;
                if views.is_some() {
                    return self.panel(env, a, store, Panel::Detail(i));
                }
            }
            Ok(Outcome::Attached(doc, msg)) => {
                s.draft.file = Some(doc);
                s.scope.file=None;
                s.transferred=None;
                s.import_request=None;
                s.last_json = true;
                s.status = msg;
            }
            Ok(Outcome::Saved(msg)) => s.status = msg,
            Ok(Outcome::Imported(report,turn,persisted)) => {
                if s.import_request.take().as_ref()==Some(&s.draft.text) {
                    s.draft.text.clear();
                    reset=true;
                }
                if let Some(t)=turn {
                    s.history.push(t);
                    if s.history.len()>20{s.history.remove(0);}
                    s.proposal=None;
                    reset=true;
                    if !persisted{s.status="Не удалось сохранить сообщение. Итог доступен в настройках импорта.".into();}
                }else if report.is_some(){
                    s.status="Перенос уже есть в истории. Задачи не дублировались.".into();
                }else {
                    s.status="Задачи сохранены. История и отмена в настройках → «Импорт задач».".into();
                }
                s.transferred=report;
                s.has_context=has_context(store,s.day).unwrap_or(true);
            }
            Ok(outcome @ (Outcome::Import(..)|Outcome::Permission(_)))=>{
                let mut can_resume=false;
                if let Some(mut q)=s.pending.take(){
                    if matches!(outcome,Outcome::Import(..)){s.import_request=Some(q.text.clone());}
                    can_resume=s.draft.text.is_empty();
                    if !can_resume { q.text.push_str("\n\n");q.text.push_str(&s.draft.text); }
                    s.draft=q;
                    s.partial.clear();
                    if let Some(v)=views.as_mut(){v.replace(env,s)?;v.messages(env,a,s)?;}
                }
                let panel=match outcome{
                    Outcome::Import(batch,next)=>{s.batch=Some(Arc::new(batch));s.import_continue=next;Panel::ConfirmImport},
                    Outcome::Permission(lookup)=>{
                        if can_resume {s.waiting=Some(Rc::new(std::cell::Cell::new(Some(lookup))));}
                        Panel::Consent(can_resume)
                    }
                    _=>unreachable!()
                };
                if views.is_some(){return self.panel(env,a,store,panel);}
                if panel==Panel::Consent(false){s.status="Дополни поручение и отправь заново. Данные не изменены.".into();}
            }
            Ok(Outcome::Estimate(prepared, cards)) => {
                if views.is_some() {
                    let question=s.draft.text.trim();
                    let question=if question.is_empty(){FULL_DEFAULT}else{question};
                    let wal=s.draft.file.as_ref().and_then(|d|d.archive.as_ref()).is_some_and(|a|a.wal);
                    let existing=s.catalog.current().and_then(|model| {
                        assignments::Card::matching(&cards,prepared.fingerprint,prepared.size,question,&model.0,wal)
                    });
                    s.prepared = Some(Arc::new(prepared));
                    if let Some(i)=existing {
                        s.report.clear();
                        s.orders=cards;
                        return self.panel(env,a,store,Panel::Existing(i));
                    }
                    return self.panel(env, a, store, Panel::ConfirmAnalysis);
                }
            }
            Ok(Outcome::Models(owner, models)) => {
                s.catalog.update(owner, models);
                s.remember(env, &self.private_dir);
                s.active = true;
            }
            Ok(Outcome::Answer(answer,sources) | Outcome::Unsaved(answer,sources)) => {
                let meta=Meta{sources,..meta};
                if unsaved {
                    s.status = "Ответ получен, но сохранить историю не удалось.".into();
                }
                if let Some(q) = s.pending.take() {
                    if s.draft.file.is_none() {
                        s.draft.file = q.file.as_deref().and_then(|f| f.follow_up());
                    }
                    let plan=proposal;
                    s.proposal=plan.as_ref().and_then(|m|Proposal::restore(m).ok());
                    let shown = crate::proposal::visible_text(&answer).trim();
                    let answer = if !shown.is_empty() {
                        shown.to_string()
                    } else if s.proposal.is_some() {
                        "Предложение готово. Выбери, что применить.".into()
                    } else {
                        "Попроси уточнить предложение.".into()
                    };
                    s.history.push(Turn {
                        meta,
                        plan,
                        caption: s.turn_label(&q,cmd),
                        question: q.text,
                        answer,
                    });
                    if s.history.len() > 20 {
                        s.history.remove(0);
                    }
                    if let Some(v)=views.as_mut(){
                        v.messages(env,a,s)?;
                    }
                }
            }
            Ok(Outcome::Logout(revoked)) => {
                PARKED.with(|slot| slot.take());
                *s = Assistant::default();
                s.loaded = true;
                s.voice.dir = self.private_dir.join("whisper-tiny");
                s.voice.giga_dir = self.private_dir.join("gigaam-v3");
                reset = true;
                s.status = if revoked {
                    "Вы вышли из ChatGPT."
                } else {
                    "Сессия очищена на устройстве. Сервер не подтвердил отзыв доступа."
                }
                .into();
            }
            Err(msg) => {
                if cmd==Command::Import && !paused && s.active && views.is_some()
                    && s.import_request.as_ref()==Some(&s.draft.text)
                    && ["Не нашёл непустую таблицу","В файле несколько равнозначных","В таблице нет названия","Нет подходящих задач"].iter().any(|p|msg.starts_with(p))
                {
                    return self.panel(env,a,store,Panel::MapImport);
                }
                s.status = msg.into();
                if cmd == Command::Login {
                    match load(env, &self.private_dir.join("assistant.sealed")) {
                        Ok(p) => s.active = p.active(),
                        Err(_) => {
                            let _ = env.exception_clear();
                        }
                    }
                }
                if matches!(cmd, Command::Analyze | Command::Resume(_)) {
                    if saved {
                        s.status = if paused {
                            "На паузе. Продолжи в «Поручениях».".into()
                        } else {
                            format!("{msg} Продолжи в «Поручениях».")
                        };
                        if let Some(q) = s.pending.take() {
                            if s.draft.file.is_none() {
                                s.draft.file = q.file;
                            }
                        }
                        reset = true;
                    }
                }
                if let Some(mut q) = s.pending.take() {
                    if cmd == Command::Analyze {
                        q.items = std::mem::take(&mut s.draft.items);
                    }
                    if !s.draft.text.is_empty() {
                        q.text.push_str("\n\n");
                        q.text.push_str(&s.draft.text);
                    }
                    s.draft = q;
                    reset = true;
                }
            }
        }
        s.partial.clear();
        if let Some(v) = views {
            if reset {
                v.replace(env, s)?;
                v.messages(env, a, s)?;
            }
            v.render(env, a, s)?;
        }
        Ok(())
    }
}

impl Ui {
    pub(super) fn accept_photo(&mut self, photo:crate::document::Document) {
        self.chat.waiting=None;
        self.chat.draft.file=Some(Arc::new(photo));
        self.chat.scope.file=None;
        self.chat.transferred=None;
        self.chat.import_request=None;
        self.chat.batch=None;
        self.chat.prepared=None;
        self.chat.status="Фото готово. Оно уйдёт в OpenAI, когда ты отправишь сообщение.".into();
    }
    pub(in crate::android) fn open_chat_text(&mut self, content: String) {
        self.chat.waiting=None;
        self.chat.batch=None;
        match crate::conversation::shared_draft(&content) {
            Ok(text) => self.chat.draft.text = text.into(),
            Err(msg) => self.chat.status = msg.into(),
        }
    }
    pub(in crate::android) fn open_chat_file(&mut self, input: Result<chat_file::Reader>) {
        self.chat.waiting=None;
        self.chat.batch=None;
        match input {
            Ok(reader) => {
                self.chat.reader = Some(Rc::new(reader));
            }
            Err(_) => {
                self.chat.status =
                    "Выбери локальный файл в «Загрузках» и поделись им с ассистентом.".into()
            }
        }
    }
}
