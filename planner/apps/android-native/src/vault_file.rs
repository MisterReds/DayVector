//! The Android picker returns one explicit grant. Never accept a backup target
//! from a shared Intent, a path supplied by a provider or a network URL.
#[path = "folder_file.rs"]
pub mod folder;
use super::{portable_file, Result};
use jni::{
    objects::{GlobalRef, JObject, JString, JValue},
    JNIEnv, JavaVM,
};
use planner_local_store::{Store, VaultPreview, VAULT_LIMIT};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;
pub const REQUEST: i32 = 0x4457;
type Secret = Zeroizing<String>;
pub enum Selection {
    Folder(Secret),
    Write(Arc<Vec<u8>>),
    Read(Secret, bool),
}
pub enum Output {
    Folder(Arc<folder::Pending>),
    Choose(Arc<Vec<u8>>),
    Preview(Arc<VaultPreview>),
    Done(String),
}
pub struct Job(Receiver<std::result::Result<Output, String>>, Instant, bool);
impl Job {
    pub fn start<F>(can_time_out: bool, work: F) -> Result<Rc<Self>>
    where
        F: FnOnce() -> Result<Output> + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("dayvector-vault".into())
            .spawn(move || {
                let result = work().map_err(|e| {
                    // Never expose a URI, credential or SQLite diagnostic in the UI.
                    let text = e.to_string();
                    if text.starts_with(|c: char| matches!(c, 'А'..='Я' | 'Ё')) {
                        text
                    } else {
                        "Ошибка чтения или записи. Проверь файл и свободное место.".into()
                    }
                });
                let _ = tx.send(result);
            })?;
        Ok(Rc::new(Self(rx, Instant::now(), can_time_out)))
    }
    pub fn poll(&self) -> Option<std::result::Result<Output, String>> {
        match self.0.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Disconnected) => {
                Some(Err("Операция прервана. Проверь результат.".into()))
            }
            Err(TryRecvError::Empty) if self.2 && self.1.elapsed() > Duration::from_secs(150) => {
                Some(Err(
                    "Хранилище не ответило. Выбери файл на устройстве.".into()
                ))
            }
            _ => None,
        }
    }
}
pub struct Ticket {
    activity: GlobalRef,
    work: RefCell<Option<Selection>>,
    result: RefCell<Option<Result<Rc<Job>>>>,
    path: PathBuf,
}
thread_local! {static OPEN:RefCell<Vec<Weak<Ticket>>>=const{RefCell::new(Vec::new())};}
impl Ticket {
    pub fn take(&self) -> Option<Result<Rc<Job>>> {
        self.result.take()
    }
    pub fn choose(
        env: &mut JNIEnv,
        a: &JObject,
        work: Selection,
        path: PathBuf,
        backup: bool,
    ) -> Result<Rc<Self>> {
        let write = matches!(work, Selection::Write(_));
        let tree = matches!(work, Selection::Folder(_));
        let action = env.new_string(if tree {
            "android.intent.action.OPEN_DOCUMENT_TREE"
        } else if write {
            "android.intent.action.CREATE_DOCUMENT"
        } else {
            "android.intent.action.OPEN_DOCUMENT"
        })?;
        let intent = env.new_object(
            "android/content/Intent",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&action)],
        )?;
        if tree {
            env.call_method(
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(1 | 2 | 64 | 128)],
            )?;
        } else {
            let cat = env.new_string("android.intent.category.OPENABLE")?;
            env.call_method(
                &intent,
                "addCategory",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&cat)],
            )?;
            let ty = env.new_string(if write {
                "application/octet-stream"
            } else {
                "*/*"
            })?;
            env.call_method(
                &intent,
                "setType",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[JValue::Object(&ty)],
            )?;
            if write {
                let key = env.new_string("android.intent.extra.TITLE")?;
                let kind = if backup { "backup" } else { "exchange" };
                let date = super::time::format(super::time::now())?
                    .replace(' ', "-")
                    .replace(':', "");
                let name = env.new_string(format!("DayVector-{kind}-{date}.dvault"))?;
                env.call_method(
                    &intent,
                    "putExtra",
                    "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                    &[JValue::Object(&key), JValue::Object(&name)],
                )?;
            }
        }
        let ticket = Rc::new(Ticket {
            activity: env.new_global_ref(a)?,
            work: RefCell::new(Some(work)),
            result: RefCell::new(None),
            path,
        });
        OPEN.with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|t| t.strong_count() != 0);
            list.push(Rc::downgrade(&ticket));
        });
        env.call_method(
            a,
            "startActivityForResult",
            "(Landroid/content/Intent;I)V",
            &[JValue::Object(&intent), JValue::Int(REQUEST)],
        )?;
        Ok(ticket)
    }
}
pub fn received(env: &mut JNIEnv, a: &JObject, result: i32, intent: &JObject) {
    let ticket = OPEN.with(|list| {
        let mut list = list.borrow_mut();
        let i = list.iter().position(|w| {
            w.upgrade()
                .is_some_and(|t| env.is_same_object(t.activity.as_obj(), a).unwrap_or(false))
        })?;
        list.swap_remove(i).upgrade()
    });
    let Some(ticket) = ticket else { return };
    let job = (|| -> Result<Rc<Job>> {
        let work = ticket.work.take().ok_or("Операция уже завершена.")?;
        if result != -1 || intent.is_null() {
            return Err("Выбор отменён. Данные не изменены.".into());
        }
        let uri = env
            .call_method(intent, "getData", "()Landroid/net/Uri;", &[])?
            .l()?;
        if uri.is_null() {
            return Err("Файл не выбран.".into());
        }
        let scheme = JString::from(
            env.call_method(&uri, "getScheme", "()Ljava/lang/String;", &[])?
                .l()?,
        );
        let flags = env.call_method(intent, "getFlags", "()I", &[])?.i()?;
        let need = if matches!(work, Selection::Folder(_)) {
            1 | 2 | 64
        } else if matches!(work, Selection::Write(_)) {
            3
        } else {
            1
        };
        if scheme.is_null()
            || String::from(env.get_string(&scheme)?) != "content"
            || flags & need != need
        {
            return Err("Хранилище не выдало доступ к файлу.".into());
        }
        let r = portable_file::resolver(env, a)?;
        let place = Document {
            uri: env.new_global_ref(uri)?,
            r: env.new_global_ref(r)?,
            vm: Arc::new(env.get_java_vm()?),
        };
        let path = ticket.path.clone();
        Job::start(true, move || match work {
            Selection::Folder(pass) => folder::connect(place, path, pass),
            Selection::Read(pass, merge) => {
                let data=place.read().map_err(|_|"Не удалось прочитать копию до 48 МБ. Проверь доступ и интернет для облачного файла.")?;
                let store = Store::open(&path)?;
                Ok(Output::Preview(Arc::new(
                    store.preview_vault(data, &pass, merge)?,
                )))
            }
            Selection::Write(bytes) => {
                place
                    .write(&bytes)
                    .map_err(|_| "Не удалось завершить запись. Не используй непроверенный файл.")?;
                if !place.read().is_ok_and(|v| v == *bytes) {
                    return Err(
                        "Файл не удалось проверить после записи. Создай новую копию.".into(),
                    );
                }
                let name = place.name().unwrap_or_else(|_| "DayVector".into());
                Ok(Output::Done(format!("Файл сохранён и проверен\n{name}\n{} КБ · храни пароль отдельно. Для облака проверь завершение загрузки в самом хранилище.",bytes.len().div_ceil(1024))))
            }
        })
    })();
    if job.is_err() {
        let _ = env.exception_clear();
    }
    ticket.result.replace(Some(job));
}
struct Document {
    uri: GlobalRef,
    r: GlobalRef,
    vm: Arc<JavaVM>,
}
impl Document {
    fn name(&self) -> Result<String> {
        let mut env = self.vm.attach_current_thread()?;
        let name = super::chat_file::name(&mut env, self.r.as_obj(), self.uri.as_obj())?;
        Ok(name.chars().filter(|c| !c.is_control()).take(170).collect())
    }
    fn read(&self) -> Result<Vec<u8>> {
        let mut env = self.vm.attach_current_thread()?;
        let stream = env
            .call_method(
                self.r.as_obj(),
                "openInputStream",
                "(Landroid/net/Uri;)Ljava/io/InputStream;",
                &[JValue::Object(self.uri.as_obj())],
            )?
            .l()?;
        if stream.is_null() {
            return Err("Файл недоступен.".into());
        }
        let result = (|| -> Result<Vec<u8>> {
            let buf = env.new_byte_array(65536)?;
            let mut bytes = Vec::new();
            loop {
                let n = env
                    .call_method(&stream, "read", "([B)I", &[JValue::Object(&buf)])?
                    .i()?;
                if n < 0 {
                    break;
                }
                if !(1..=65536).contains(&n) || bytes.len() + n as usize > VAULT_LIMIT {
                    return Err("Размер файла превышает 48 МБ.".into());
                }
                let mut chunk = [0i8; 65536];
                env.get_byte_array_region(&buf, 0, &mut chunk[..n as usize])?;
                bytes.extend(chunk[..n as usize].iter().map(|v| *v as u8));
            }
            Ok(bytes)
        })();
        if result.is_err() {
            let _ = env.exception_clear();
        }
        env.call_method(&stream, "close", "()V", &[])?;
        result
    }
    fn write(&self, bytes: &[u8]) -> Result<()> {
        let mut env = self.vm.attach_current_thread()?;
        let stream = env
            .call_method(
                self.r.as_obj(),
                "openOutputStream",
                "(Landroid/net/Uri;)Ljava/io/OutputStream;",
                &[JValue::Object(self.uri.as_obj())],
            )?
            .l()?;
        if stream.is_null() {
            return Err("Файл недоступен.".into());
        }
        let result = (|| -> Result<()> {
            for chunk in bytes.chunks(65536) {
                env.with_local_frame(8, |env| -> Result<()> {
                    let data = env.byte_array_from_slice(chunk)?;
                    env.call_method(&stream, "write", "([B)V", &[JValue::Object(&data)])?;
                    Ok(())
                })?;
            }
            env.call_method(&stream, "flush", "()V", &[])?;
            Ok(())
        })();
        if result.is_err() {
            let _ = env.exception_clear();
        }
        env.call_method(&stream, "close", "()V", &[])?;
        result
    }
}
