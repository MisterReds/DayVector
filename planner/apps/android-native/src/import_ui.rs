//! The local importer deliberately owns its own Android picker. Files selected
//! here never enter an assistant draft, request, history or account storage.
use super::super::chat_file;
use super::*;
use crate::document::Document;
use planner_local_store::task_import::{Batch, Receipt, RECEIPTS_PER_PAGE};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};
type R<T> = std::result::Result<T, &'static str>;
const STORAGE: &str = "Не удалось открыть хранилище на телефоне.";
pub(super) fn preview(doc: &Document, stop: &AtomicBool, path: &Path) -> R<Batch> {
    let db = Store::open(path).map_err(|_| STORAGE)?;
    if let Some(raw) = doc.list_text() {
        let text = planner_local_store::PortableImport::preview_lines(raw)
            .map_err(|_| "Не удалось прочитать список. Выбери TXT с одной задачей на строку.")?;
        let mut batch = Batch::from_list(&text)?.compare(&db)?;
        batch.preview = format!("{}\n{}", doc.label, batch.preview);
        return Ok(batch);
    }
    let archive = doc
        .archive
        .as_ref()
        .filter(|d| d.database)
        .ok_or("Выбери TXT, SQLite, ZIP с базой или JSON из меню «В файл» в чате.")?;
    let mut batch = Batch::prepare_local(&doc.tables().collect::<Vec<_>>(), stop, |s| {
        time::parse(s).ok().flatten()
    })?
    .compare(&db)?;
    let warnings = if archive.skipped.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", archive.skipped)
    };
    batch.preview = format!("{}\n{warnings}{}", doc.label, batch.preview);
    Ok(batch)
}
#[derive(Clone)]
pub(super) enum Cmd {
    Pick,
    Confirm,
    Back,
    Cancel,
    Show(Receipt),
}
enum Response {
    Ready(Batch),
    Done(String),
}
struct Work {
    rx: Receiver<R<Response>>,
    stop: Arc<AtomicBool>,
    writing: bool,
}
impl Work {
    fn start(
        writing: bool,
        start: impl FnOnce(&AtomicBool) -> R<Response> + Send + 'static,
    ) -> Result<Rc<Self>> {
        let (tx, rx) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        std::thread::Builder::new()
            .name("dayvector-import".into())
            .spawn(move || {
                let result = start(&token);
                let _ = tx.send(result);
            })?;
        Ok(Rc::new(Self { rx, stop, writing }))
    }
}
#[derive(Default, Clone)]
pub(super) struct Screen {
    status: String,
    chosen: Option<Receipt>,
    batch: Option<Arc<Batch>>,
    file: Option<Rc<chat_file::Selection>>,
    reader: Option<Rc<chat_file::Reader>>,
    work: Option<Rc<Work>>,
}
impl Screen {
    pub(super) fn selected_id(&self) -> Option<i64> {
        self.chosen.as_ref().map(|r| r.id)
    }
    pub(super) fn report(r: Receipt) -> Self {
        Self {
            chosen: Some(r),
            ..Self::default()
        }
    }
    fn busy(&self) -> bool {
        self.file.is_some() || self.reader.is_some() || self.work.is_some()
    }
    fn finish(&mut self, msg: impl Into<String>) {
        *self = Self {
            status: msg.into(),
            ..Default::default()
        };
    }
}
fn caption(r: &Receipt) -> String {
    let date = time::short_date(r.created).unwrap_or_default();
    let state = if r.in_trash {
        "В корзине"
    } else {
        "Добавлено"
    };
    format!(
        "{date} · {}\n{state} — {} · совпадений — {} · пропущено — {}",
        r.source, r.added, r.existing, r.skipped
    )
}
impl Ui {
    pub(super) fn transfer_list(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
        list: planner_local_store::PortableImport,
    ) -> Result<()> {
        let path = self.private_dir.join("planner.sqlite3");
        self.import = Screen {
            status: "Сверяю строки с задачами на телефоне…".into(),
            work: Some(Work::start(false, move |_| {
                let db = Store::open(&path).map_err(|_| STORAGE)?;
                Batch::from_list(&list)?.compare(&db).map(Response::Ready)
            })?),
            ..Default::default()
        };
        self.push_page(env, a, store, Page::Import)
    }
    pub(super) fn build_import(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
        store: &Store,
    ) -> Result<()> {
        let s = self.import.clone();
        let busy = s.busy();
        let stop = s.work.as_ref().is_some_and(|w| !w.writing);
        let home = !busy && s.chosen.is_none() && s.batch.is_none();
        let count = if home { store.import_count()? } else { 0 };
        let history = count > 0;
        let previous = s.batch.as_ref().and_then(|b| b.previous_import());
        let (title, info, cta) = if busy {
            ("Импорт задач", String::new(), String::new())
        } else if let Some(b) = &s.batch {
            let label = if b.to_add() > 0 {
                format!("Добавить задачи · {}", b.to_add())
            } else {
                String::new()
            };
            let title = if previous.is_some() {
                "Перенос найден"
            } else {
                "Проверь перенос"
            };
            (title, b.preview.clone(), label)
        } else if let Some(r) = &s.chosen {
            let label = if r.in_trash {
                "Вернуть из корзины"
            } else {
                "Убрать в корзину"
            };
            ("Результат импорта",format!("{}\n\nИзменятся только задачи из этого переноса. Если после него были правки или появились подзадачи, групповое действие остановится.\n\nКорзина не удаляет записи с домашнего сервера. При обмене через папку её состояние передаётся.",caption(r)),label.to_owned())
        } else {
            ("Импорт задач","Выбери список TXT, базу SQLite, ZIP с базой или JSON с таблицами из DayVector. Приложение найдёт задачи на телефоне и покажет, что можно перенести. Вход в ChatGPT не нужен.".into(),String::new())
        };
        let status = s.status.clone();
        for (id, t, visible_) in [
            ("import_title", title, true),
            ("import_info", &info, !busy),
            ("import_status", &status, !status.is_empty()),
            ("import_busy", "", busy),
            ("import_history", "", history),
        ] {
            let el = view(env, a, root, id)?;
            visible(env, &el, visible_)?;
            if !t.is_empty() {
                set_text(env, &el, t)?;
            }
        }
        if let Some(r) = previous.filter(|_| !busy) {
            // Separate this target from the confirmation on the next screen.
            let el = view(env, a, root, "import_receipt")?;
            visible(env, &el, true)?;
            self.bind(
                env,
                a,
                root,
                "import_receipt",
                Action::Import(Cmd::Show(r.clone())),
            )?;
        }
        for (id, show, cmd) in [
            ("import_back", !busy, Cmd::Back),
            ("import_pick", home, Cmd::Pick),
            ("import_confirm", !busy && !cta.is_empty(), Cmd::Confirm),
            ("import_cancel", stop || (!home && !busy), Cmd::Cancel),
        ] {
            let el = view(env, a, root, id)?;
            visible(env, &el, show)?;
            if show {
                if id == "import_confirm" {
                    button_text(env, &el, &cta)?;
                }
                if id == "import_cancel" && cta.is_empty() && !stop {
                    button_text(env, &el, "Закрыть")?;
                }
                self.bind(env, a, root, id, Action::Import(cmd))?;
            }
        }
        if let Some(r) = &s.chosen {
            if !r.in_trash && !busy {
                let el = view(env, a, root, "import_inbox")?;
                visible(env, &el, true)?;
                button_text(env, &el, "Посмотреть добавленные задачи")?;
                self.bind(
                    env,
                    a,
                    root,
                    "import_inbox",
                    Action::Push(Page::Imported(r.id)),
                )?;
            }
        }
        if history {
            let inbox = view(env, a, root, "import_inbox")?;
            visible(env, &inbox, true)?;
            self.bind(env, a, root, "import_inbox", Action::Push(Page::Inbox))?;
            let list = view(env, a, root, "import_runs")?;
            let (offset, _) = self.page_controls(env, a, &list, count, RECEIPTS_PER_PAGE)?;
            for r in store.imports_from(offset)? {
                env.with_local_frame(12, |env| -> Result<()> {
                    let el = inflate(env, a, "task_row")?;
                    button_text(env, &el, &caption(&r))?;
                    add(env, &list, &el)?;
                    self.clicks.push(Click {
                        button: env.new_global_ref(el)?,
                        action: Action::Import(Cmd::Show(r)),
                    });
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
    pub(super) fn import_command(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
        cmd: Cmd,
    ) -> Result<()> {
        let s = &mut self.import;
        if s.busy() {
            if let Some(w) = s
                .work
                .as_ref()
                .filter(|w| !w.writing && matches!(cmd, Cmd::Cancel))
            {
                w.stop.store(true, Ordering::Release);
                s.finish("Проверка отменена. Задачи не изменены.");
                self.show(env, a, store, Page::Import)?;
            }
            return Ok(());
        }
        let path = self.private_dir.join("planner.sqlite3");
        match cmd {
            Cmd::Back if s.batch.is_none() && s.chosen.is_none() => {
                return self.pop_page(env, a, store)
            }
            Cmd::Back | Cmd::Cancel => s.finish(""),
            Cmd::Pick => match chat_file::pick(env, a) {
                Ok(t) => {
                    s.file = Some(t);
                    s.status = "Выбери файл с задачами…".into();
                }
                Err(_) => {
                    let _ = env.exception_clear();
                    s.finish("Не удалось открыть выбор файлов.");
                }
            },
            Cmd::Show(r) => {
                // Leave the preview before showing the receipt. A subsequent
                // confirmation operates on the group, never on the file.
                let latest = store.import_receipt(r.id)?;
                if let Some(now) = latest.filter(|v| v.created == r.created && v.source == r.source)
                {
                    *s = Screen::report(now);
                } else {
                    s.finish("Этот перенос уже недоступен. Проверь историю импорта.");
                }
            }
            Cmd::Confirm => {
                if let Some(batch) = s.batch.take() {
                    self.list_offset = 0;
                    s.status = "Сохраняю задачи на телефоне…".into();
                    s.work = Some(Work::start(true, move |_| {
                        let (added, existing) =
                            batch.apply(&mut Store::open(&path).map_err(|_| STORAGE)?)?;
                        Ok(Response::Done(format!("Добавлено — {added} · совпадений — {existing}. Открытые задачи во «Входящих». Выполненные в «Завершённых».")))
                    })?);
                } else if let Some(r) = s.chosen.take() {
                    s.status = "Проверяю, что задачи не изменились…".into();
                    s.work = Some(Work::start(true, move |_| {
                        let mut db = Store::open(&path).map_err(|_| STORAGE)?;
                        db.set_import_trash(&r)?;
                        let verb = if r.in_trash {
                            "Вернулось из корзины"
                        } else {
                            "Перемещено в корзину"
                        };
                        Ok(Response::Done(format!("{verb} — {}.", r.added)))
                    })?);
                }
            }
        }
        self.show(env, a, store, Page::Import)
    }
    pub(super) fn poll_import(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
    ) -> Result<()> {
        if self.page != Page::Import {
            return Ok(());
        }
        let s = &mut self.import;
        if let Some(result) = s.file.as_ref().and_then(|f| f.take(env, a)) {
            s.file = None;
            match result {
                chat_file::Outcome::Cancelled => s.finish("Выбор отменён. Задачи не изменены."),
                chat_file::Outcome::Unreadable => {
                    s.finish("Нет доступа к файлу. Выбери копию в «Загрузках».")
                }
                chat_file::Outcome::Selected(r) => {
                    s.reader = Some(Rc::new(r));
                    s.status = "Читаю файл…".into();
                }
            }
        } else if let Some(result) = s.reader.as_ref().and_then(|r| r.poll()) {
            s.reader = None;
            match result {
                Ok(doc) => {
                    s.status = "Проверяю связи и совпадения на телефоне…".into();
                    let path = self.private_dir.join("planner.sqlite3");
                    s.work = Some(Work::start(false, move |stop| {
                        preview(&doc, stop, &path).map(Response::Ready)
                    })?);
                }
                Err(e) => s.finish(e),
            }
        } else if let Some(work) = &s.work {
            match work.rx.try_recv() {
                Ok(Ok(Response::Ready(b))) => {
                    s.finish("");
                    s.batch = Some(Arc::new(b));
                }
                Ok(Ok(Response::Done(t))) => s.finish(t),
                Ok(Err(e)) => s.finish(e),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    s.finish("Проверка прервалась. Сверь историю импорта.")
                }
            }
        } else {
            return Ok(());
        }
        self.show(env, a, store, Page::Import)
    }
}
