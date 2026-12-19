//! Separate share target, never confused with backup restoration.
use super::{portable_file, Result};
use crate::document::{Document, LIMIT};
use jni::{
    objects::{JObject, JString, JValue},
    JNIEnv,
};
use std::{
    io::Read,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
type ReadResult = std::result::Result<Document, &'static str>;
pub struct Reader(Receiver<ReadResult>, Instant);
impl Reader {
    pub fn poll(&self) -> Option<ReadResult> {
        match self.0.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) if self.1.elapsed() < Duration::from_secs(15) => None,
            _ => Some(Err(
                "Файл не открылся. Выбери локальную копию из «Загрузок».",
            )),
        }
    }
}
pub fn is_chat(env: &mut JNIEnv, a: &JObject) -> Result<bool> {
    let intent = env
        .call_method(a, "getIntent", "()Landroid/content/Intent;", &[])?
        .l()?;
    if intent.is_null() {
        return Ok(false);
    }
    let component = env
        .call_method(
            &intent,
            "getComponent",
            "()Landroid/content/ComponentName;",
            &[],
        )?
        .l()?;
    if component.is_null() {
        return Ok(false);
    }
    let name = JString::from(
        env.call_method(component, "getClassName", "()Ljava/lang/String;", &[])?
            .l()?,
    );
    let name: String = env.get_string(&name)?.into();
    if name.ends_with(".ChatFile") {
        return Ok(true);
    }
    // Android may group the assistant with the regular DayVector share
    // target. While a composer is expecting a file, accept either one for
    // common file types. Never intercept VIEW, .dvmod or a backup MIME.
    if !WAITING.with(|slot| {
        slot.borrow()
            .upgrade()
            .is_some_and(|w| w.started.elapsed() < Duration::from_secs(300))
    }) {
        return Ok(false);
    }
    let key = env.new_string("android.intent.extra.STREAM")?;
    if !env
        .call_method(
            &intent,
            "hasExtra",
            "(Ljava/lang/String;)Z",
            &[JValue::Object(&key)],
        )?
        .z()?
    {
        return Ok(false);
    }
    for (method, values) in [
        ("getAction", &["android.intent.action.SEND"][..]),
        (
            "getType",
            &["application/zip", "text/plain", "application/json"][..],
        ),
    ] {
        let raw = JString::from(
            env.call_method(&intent, method, "()Ljava/lang/String;", &[])?
                .l()?,
        );
        if raw.is_null() {
            return Ok(false);
        }
        let value: String = env.get_string(&raw)?.into();
        if !values.contains(&value.as_str()) {
            return Ok(false);
        }
    }
    Ok(true)
}
fn name(env: &mut JNIEnv, resolver: &JObject, uri: &JObject) -> Result<String> {
    let null = JObject::null();
    let args = [
        JValue::Object(uri),
        JValue::Object(&null),
        JValue::Object(&null),
        JValue::Object(&null),
        JValue::Object(&null),
    ];
    let cursor=env.call_method(resolver,"query","(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Landroid/database/Cursor;",&args)?.l()?;
    if cursor.is_null() {
        return Ok(String::new());
    }
    let result = (|| -> Result<String> {
        let col = env.new_string("_display_name")?;
        let i = env
            .call_method(
                &cursor,
                "getColumnIndex",
                "(Ljava/lang/String;)I",
                &[JValue::Object(&col)],
            )?
            .i()?;
        if i < 0 || !env.call_method(&cursor, "moveToFirst", "()Z", &[])?.z()? {
            return Ok(String::new());
        }
        let name = JString::from(
            env.call_method(
                &cursor,
                "getString",
                "(I)Ljava/lang/String;",
                &[JValue::Int(i)],
            )?
            .l()?,
        );
        let s = env.get_string(&name)?.into();
        Ok(s)
    })();
    if env.exception_check()? {
        env.exception_clear()?;
    }
    env.call_method(cursor, "close", "()V", &[])?;
    result
}
pub fn start(env: &mut JNIEnv, a: &JObject) -> Result<Reader> {
    let intent = env
        .call_method(a, "getIntent", "()Landroid/content/Intent;", &[])?
        .l()?;
    let key = env.new_string("android.intent.extra.STREAM")?;
    let uri = env
        .call_method(
            &intent,
            "getParcelableExtra",
            "(Ljava/lang/String;)Landroid/os/Parcelable;",
            &[JValue::Object(&key)],
        )?
        .l()?;
    portable_file::verify_grant(env, a, &intent, &uri)?;
    read_uri(env, a, &uri)
}

const PICK_DOCUMENT: i32 = 0x4456;

pub enum Outcome {
    Cancelled,
    Selected(Reader),
    Unreadable,
}
pub struct Selection {
    activity: jni::objects::GlobalRef,
    outcome: RefCell<Option<Outcome>>,
}
impl Selection {
    pub fn take(&self) -> Option<Outcome> {
        self.outcome.borrow_mut().take()
    }
}

// Android dispatches results on the same UI thread that started the picker.
// Keep weak references so a discarded composer can never retain its activity.
thread_local! {
    static PICKERS: RefCell<Vec<Weak<Selection>>> = const { RefCell::new(Vec::new()) };
}

extern "system" fn on_activity_result(
    mut env: JNIEnv,
    activity: JObject,
    request: jni::sys::jint,
    result: jni::sys::jint,
    data: JObject,
) {
    if request != PICK_DOCUMENT {
        return;
    }
    let pending = PICKERS.with(|list| {
        let mut list = list.borrow_mut();
        let pos = list.iter().position(|entry| {
            entry.upgrade().is_some_and(|s| {
                env.is_same_object(s.activity.as_obj(), &activity)
                    .unwrap_or(false)
            })
        })?;
        list.swap_remove(pos).upgrade()
    });
    let Some(pending) = pending else {
        return;
    };
    let outcome = if result != -1 {
        // Activity.RESULT_OK
        Outcome::Cancelled
    } else if data.is_null() {
        Outcome::Unreadable
    } else {
        match picked(&mut env, &activity, &data) {
            Ok(reader) => Outcome::Selected(reader),
            Err(_) => {
                let _ = env.exception_clear();
                Outcome::Unreadable
            }
        }
    };
    pending.outcome.replace(Some(outcome));
}

/// Register only on the app's own Activity with a matching native declaration.
pub fn bind_result(env: &mut JNIEnv, activity: &JObject) -> Result<bool> {
    let class = env.get_object_class(activity)?;
    let name = JString::from(
        env.call_method(&class, "getName", "()Ljava/lang/String;", &[])?
            .l()?,
    );
    let name: String = env.get_string(&name)?.into();
    if name != "org.misterreds.dayvector.DocumentActivity" {
        return Ok(false);
    }
    env.register_native_methods(
        class,
        &[jni::NativeMethod {
            name: "onActivityResult".into(),
            sig: "(IILandroid/content/Intent;)V".into(),
            fn_ptr: on_activity_result as *const () as *mut std::ffi::c_void,
        }],
    )?;
    Ok(true)
}

/// Request a single openable item. No broad storage permission or persistent grant.
pub fn pick(env: &mut JNIEnv, a: &JObject) -> Result<Rc<Selection>> {
    let action = env.new_string("android.intent.action.OPEN_DOCUMENT")?;
    let intent = env.new_object(
        "android/content/Intent",
        "(Ljava/lang/String;)V",
        &[JValue::Object(&action)],
    )?;
    let category = env.new_string("android.intent.category.OPENABLE")?;
    env.call_method(
        &intent,
        "addCategory",
        "(Ljava/lang/String;)Landroid/content/Intent;",
        &[JValue::Object(&category)],
    )?;
    let ty = env.new_string("*/*")?;
    env.call_method(
        &intent,
        "setType",
        "(Ljava/lang/String;)Landroid/content/Intent;",
        &[JValue::Object(&ty)],
    )?;
    let types = [
        "text/plain",
        "text/markdown",
        "text/csv",
        "text/calendar",
        "text/tab-separated-values",
        "application/json",
        "application/pdf",
        "application/zip",
        "application/x-zip-compressed",
        "application/x-zip",
        "application/octet-stream",
        "image/png",
        "image/jpeg",
        "image/webp",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ];
    let accepted = env.new_object_array(types.len() as i32, "java/lang/String", JObject::null())?;
    for (index, mime) in types.iter().enumerate() {
        let value = env.new_string(mime)?;
        env.set_object_array_element(&accepted, index as i32, &value)?;
        env.delete_local_ref(value)?;
    }
    let key = env.new_string("android.intent.extra.MIME_TYPES")?;
    env.call_method(
        &intent,
        "putExtra",
        "(Ljava/lang/String;[Ljava/lang/String;)Landroid/content/Intent;",
        &[JValue::Object(&key), JValue::Object(&accepted)],
    )?;
    let ticket = Rc::new(Selection {
        activity: env.new_global_ref(a)?,
        outcome: RefCell::new(None),
    });
    PICKERS.with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|e| e.strong_count() != 0);
        list.push(Rc::downgrade(&ticket));
    });
    env.call_method(
        a,
        "startActivityForResult",
        "(Landroid/content/Intent;I)V",
        &[JValue::Object(&intent), JValue::Int(PICK_DOCUMENT)],
    )?;
    Ok(ticket)
}

/// Only for the actual activity result, never an incoming VIEW or SEND intent.
pub fn picked(env: &mut JNIEnv, a: &JObject, intent: &JObject) -> Result<Reader> {
    let uri = env
        .call_method(intent, "getData", "()Landroid/net/Uri;", &[])?
        .l()?;
    portable_file::verify_grant(env, a, intent, &uri)?;
    read_uri(env, a, &uri)
}

fn read_uri(env: &mut JNIEnv, a: &JObject, uri: &JObject) -> Result<Reader> {
    let uri = env.new_global_ref(uri)?;
    let r = portable_file::resolver(env, a)?;
    let r = env.new_global_ref(r)?;
    let vm = env.get_java_vm()?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("dayvector-document".into())
        .spawn(move || {
            let read = (|| -> Result<ReadResult> {
                let mut env = vm.attach_current_thread()?;
                let ty = JString::from(
                    env.call_method(
                        &r,
                        "getType",
                        "(Landroid/net/Uri;)Ljava/lang/String;",
                        &[JValue::Object(uri.as_obj())],
                    )?
                    .l()?,
                );
                let mime: String = if ty.is_null() {
                    String::new()
                } else {
                    env.get_string(&ty)?.into()
                };
                let label = name(&mut env, r.as_obj(), uri.as_obj())?;
                let mode = env.new_string("r")?;
                let desc = env
                    .call_method(
                        &r,
                        "openFileDescriptor",
                        "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
                        &[JValue::Object(uri.as_obj()), JValue::Object(&mode)],
                    )?
                    .l()?;
                let file = portable_file::owned_file(&mut env, &desc)?;
                let meta = file.metadata()?;
                if !meta.is_file() || meta.len() > LIMIT as u64 {
                    return Ok(Err("Выбери локальный файл до 5 МБ."));
                }
                let mut bytes = Vec::new();
                file.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
                Ok(Document::new(&label, &mime, bytes))
            })();
            let _ = tx.send(read.unwrap_or(Err("Не удалось прочитать выбранный файл.")));
        })?;
    Ok(Reader(rx, Instant::now()))
}

// A text share creates a draft in this activity. Never read the clipboard,
// open a URL from the message, or mistake an attached file's caption for it.
pub fn shared_text(env: &mut JNIEnv, a: &JObject) -> Result<Option<String>> {
    let intent = env
        .call_method(a, "getIntent", "()Landroid/content/Intent;", &[])?
        .l()?;
    for (method, expected) in [
        ("getAction", "android.intent.action.SEND"),
        ("getType", "text/plain"),
    ] {
        let raw = JString::from(
            env.call_method(&intent, method, "()Ljava/lang/String;", &[])?
                .l()?,
        );
        if raw.is_null() {
            return Ok(None);
        }
        let value: String = env.get_string(&raw)?.into();
        if value != expected {
            return Ok(None);
        }
    }
    let key = env.new_string("android.intent.extra.STREAM")?;
    if env
        .call_method(
            &intent,
            "hasExtra",
            "(Ljava/lang/String;)Z",
            &[JValue::Object(&key)],
        )?
        .z()?
    {
        return Ok(None);
    }
    let key = env.new_string("android.intent.extra.TEXT")?;
    let chars = env
        .call_method(
            &intent,
            "getCharSequenceExtra",
            "(Ljava/lang/String;)Ljava/lang/CharSequence;",
            &[JValue::Object(&key)],
        )?
        .l()?;
    if chars.is_null() {
        return Ok(None);
    }
    let string = JString::from(
        env.call_method(&chars, "toString", "()Ljava/lang/String;", &[])?
            .l()?,
    );
    let text: String = env.get_string(&string)?.into();
    Ok(Some(text))
}

// The Android share target can run as another instance of NativeActivity.
// Pass only a validated, fully read attachment back to the waiting composer.
// Weak reference: going back, closing chat or destroying the original screen
// never keeps that screen or its conversation alive.
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
pub struct Waiting {
    started: Instant,
    result: RefCell<Option<ReadResult>>,
    task: i32,
}
thread_local! {
    static WAITING: RefCell<Weak<Waiting>> = RefCell::default();
}
impl Waiting {
    pub fn launch(env: &mut JNIEnv, a: &JObject) -> Result<Rc<Self>> {
        let task = env.call_method(a, "getTaskId", "()I", &[])?.i()?;
        let action = env.new_string("android.intent.action.VIEW_DOWNLOADS")?;
        let intent = env.new_object(
            "android/content/Intent",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&action)],
        )?;
        // Don't resume a stale multi-selection when opening Downloads again.
        let no_history = env
            .get_static_field("android/content/Intent", "FLAG_ACTIVITY_NO_HISTORY", "I")?
            .i()?;
        env.call_method(
            &intent,
            "addFlags",
            "(I)Landroid/content/Intent;",
            &[JValue::Int(no_history)],
        )?;
        env.call_method(
            a,
            "startActivity",
            "(Landroid/content/Intent;)V",
            &[JValue::Object(&intent)],
        )?;
        let waiting = Rc::new(Self {
            started: Instant::now(),
            result: RefCell::new(None),
            task,
        });
        WAITING.with(|slot| slot.replace(Rc::downgrade(&waiting)));
        let tip = env.new_string("Зажми файл → Поделиться → DayVector · Ассистент")?;
        let toast = env
            .call_static_method(
                "android/widget/Toast",
                "makeText",
                "(Landroid/content/Context;Ljava/lang/CharSequence;I)Landroid/widget/Toast;",
                &[JValue::Object(a), JValue::Object(&tip), JValue::Int(1)],
            )?
            .l()?;
        env.call_method(toast, "show", "()V", &[])?;
        Ok(waiting)
    }
    pub fn receiver() -> Option<Weak<Self>> {
        WAITING.with(|slot| {
            let pending = slot.take();
            (pending.upgrade()?.started.elapsed() < Duration::from_secs(300)).then_some(pending)
        })
    }
    pub fn ready(&self) -> bool {
        self.result.borrow().is_some()
    }
    pub fn take(&self) -> Option<ReadResult> {
        self.result.borrow_mut().take()
    }
    pub fn deliver(&self, env: &mut JNIEnv, a: &JObject, result: ReadResult) -> Result<()> {
        self.result.replace(Some(result));
        let task = env.call_method(a, "getTaskId", "()I", &[])?.i()?;
        if task == self.task {
            let cls = env.find_class("android/app/NativeActivity")?;
            let intent = env.new_object(
                "android/content/Intent",
                "(Landroid/content/Context;Ljava/lang/Class;)V",
                &[JValue::Object(a), JValue::Object(&cls)],
            )?;
            env.call_method(
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(0x24000000)],
            )?;
            env.call_method(
                a,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )?;
        } else {
            let service = env.new_string("activity")?;
            let manager = env
                .call_method(
                    a,
                    "getSystemService",
                    "(Ljava/lang/String;)Ljava/lang/Object;",
                    &[JValue::Object(&service)],
                )?
                .l()?;
            let list = env
                .call_method(manager, "getAppTasks", "()Ljava/util/List;", &[])?
                .l()?;
            for i in 0..env.call_method(&list, "size", "()I", &[])?.i()?.min(16) {
                let app_task = env
                    .call_method(&list, "get", "(I)Ljava/lang/Object;", &[JValue::Int(i)])?
                    .l()?;
                let info = env
                    .call_method(
                        &app_task,
                        "getTaskInfo",
                        "()Landroid/app/ActivityManager$RecentTaskInfo;",
                        &[],
                    )?
                    .l()?;
                if !info.is_null() && env.get_field(&info, "id", "I")?.i()? == self.task {
                    env.call_method(&app_task, "moveToFront", "()V", &[])?;
                    break;
                }
            }
        }
        env.call_method(a, "finish", "()V", &[])?;
        Ok(())
    }
}
