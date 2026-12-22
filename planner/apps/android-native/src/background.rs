//! The worker owns the lifetime of an explicit, non-exported dataSync service.
//! No Activity, file name, prompt or answer is retained by the service.
use super::Result;
use jni::{
    objects::{GlobalRef, JClass, JObject, JValue},
    JNIEnv, JavaVM, NativeMethod,
};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

const CLASS: &str = "org.misterreds.dayvector.AssistantService";
const WORK: i32 = 813;
const DONE: i32 = 814;
static CURRENT: Mutex<Option<Running>> = Mutex::new(None);
struct Running {
    service: Option<GlobalRef>,
    cancel: Arc<AtomicBool>,
    analysis: bool,
    tap: GlobalRef,
}
pub struct Ticket {
    app: GlobalRef,
    vm: JavaVM,
    tap: GlobalRef,
    finished: bool,
}

fn manager<'a>(env: &mut JNIEnv<'a>, ctx: &JObject) -> Result<JObject<'a>> {
    let name = env.new_string("notification")?;
    Ok(env
        .call_method(
            ctx,
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            &[JValue::Object(&name)],
        )?
        .l()?)
}
fn sdk(env: &mut JNIEnv) -> Result<i32> {
    Ok(env
        .get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?
        .i()?)
}
fn permission(env: &mut JNIEnv, a: &JObject, path: &Path) -> Result<()> {
    let asked = path.with_file_name("notification-asked");
    if sdk(env)? < 33 || asked.exists() {
        return Ok(());
    }
    let name = env.new_string("android.permission.POST_NOTIFICATIONS")?;
    if env
        .call_method(
            a,
            "checkSelfPermission",
            "(Ljava/lang/String;)I",
            &[JValue::Object(&name)],
        )?
        .i()?
        != 0
    {
        let list = env.new_object_array(1, "java/lang/String", &name)?;
        env.call_method(
            a,
            "requestPermissions",
            "([Ljava/lang/String;I)V",
            &[JValue::Object(&list), JValue::Int(813)],
        )?;
    }
    std::fs::write(asked, [])?;
    Ok(())
}
const RETURN: &str = "org.misterreds.dayvector.OPEN_REPLY";
thread_local! {
    static SHOW:std::cell::Cell<bool>=const { std::cell::Cell::new(false) };
}
pub fn requested() -> bool {
    SHOW.with(|v| v.replace(false))
}
pub fn returning(env: &mut JNIEnv, intent: &JObject) -> Result<bool> {
    let action = env
        .call_method(intent, "getAction", "()Ljava/lang/String;", &[])?
        .l()?;
    if action.is_null() {
        return Ok(false);
    }
    let name = jni::objects::JString::from(action);
    let value: String = env.get_string(&name)?.into();
    Ok(value == RETURN)
}
pub extern "system" fn new_intent(mut env: JNIEnv, _: JObject, intent: JObject) {
    if returning(&mut env, &intent).unwrap_or(false) {
        SHOW.with(|v| v.set(true));
    }
    let _ = env.exception_clear();
}
fn open_reply(env: &mut JNIEnv, a: &JObject) -> Result<GlobalRef> {
    // Reuse the initiating alias. Never copy ACTION_SEND data or URI grants.
    let source = env
        .call_method(a, "getIntent", "()Landroid/content/Intent;", &[])?
        .l()?;
    let alias = env
        .call_method(
            source,
            "getComponent",
            "()Landroid/content/ComponentName;",
            &[],
        )?
        .l()?;
    let action = env.new_string(RETURN)?;
    let open = env.new_object(
        "android/content/Intent",
        "(Ljava/lang/String;)V",
        &[JValue::Object(&action)],
    )?;
    env.call_method(
        &open,
        "setComponent",
        "(Landroid/content/ComponentName;)Landroid/content/Intent;",
        &[JValue::Object(&alias)],
    )?;
    env.call_method(
        &open,
        "addFlags",
        "(I)Landroid/content/Intent;",
        &[JValue::Int(0x30000000)],
    )?; // NEW_TASK | SINGLE_TOP
    let tap = env
        .call_static_method(
            "android/app/PendingIntent",
            "getActivity",
            "(Landroid/content/Context;ILandroid/content/Intent;I)Landroid/app/PendingIntent;",
            &[
                JValue::Object(a),
                JValue::Int(WORK),
                JValue::Object(&open),
                JValue::Int(0x04000000),
            ],
        )?
        .l()?;
    Ok(env.new_global_ref(tap)?)
}
fn notification<'a>(
    env: &mut JNIEnv<'a>,
    ctx: &JObject,
    label: &str,
    tap: Option<&GlobalRef>,
    working: bool,
) -> Result<JObject<'a>> {
    let channel = env.new_string("assistant")?;
    let name = env.new_string("Ассистент DayVector")?;
    let settings = env.new_object(
        "android/app/NotificationChannel",
        "(Ljava/lang/String;Ljava/lang/CharSequence;I)V",
        &[
            JValue::Object(&channel),
            JValue::Object(&name),
            JValue::Int(2),
        ],
    )?;
    let nm = manager(env, ctx)?;
    env.call_method(
        nm,
        "createNotificationChannel",
        "(Landroid/app/NotificationChannel;)V",
        &[JValue::Object(&settings)],
    )?;
    let b = env.new_object(
        "android/app/Notification$Builder",
        "(Landroid/content/Context;Ljava/lang/String;)V",
        &[JValue::Object(ctx), JValue::Object(&channel)],
    )?;
    let title = env.new_string(label)?;
    let subtitle = env.new_string("Открыть чат")?;
    let icon = env
        .get_static_field("android/R$drawable", "stat_notify_sync", "I")?
        .i()?;
    let mut set = |method: &str, param: &str, v: JValue| -> Result<()> {
        env.call_method(
            &b,
            method,
            format!("({param})Landroid/app/Notification$Builder;"),
            &[v],
        )?;
        Ok(())
    };
    set("setSmallIcon", "I", JValue::Int(icon))?;
    set(
        "setContentTitle",
        "Ljava/lang/CharSequence;",
        JValue::Object(&title),
    )?;
    set(
        "setContentText",
        "Ljava/lang/CharSequence;",
        JValue::Object(&subtitle),
    )?;
    if let Some(tap) = tap {
        set(
            "setContentIntent",
            "Landroid/app/PendingIntent;",
            JValue::Object(tap.as_obj()),
        )?;
    }
    set("setOngoing", "Z", JValue::Bool(working.into()))?;
    set("setAutoCancel", "Z", JValue::Bool((!working).into()))?;
    set("setOnlyAlertOnce", "Z", JValue::Bool(1))?;
    if working && sdk(env)? >= 31 {
        env.call_method(
            &b,
            "setForegroundServiceBehavior",
            "(I)Landroid/app/Notification$Builder;",
            &[JValue::Int(1)],
        )?;
    }
    Ok(env
        .call_method(&b, "build", "()Landroid/app/Notification;", &[])?
        .l()?)
}
fn stop(env: &mut JNIEnv, service: &JObject) {
    let _ = env.call_method(service, "stopSelf", "()V", &[]);
    let _ = env.exception_clear();
}
extern "system" fn bind(_: JNIEnv, _: JObject, _: JObject) -> jni::sys::jobject {
    std::ptr::null_mut()
}
extern "system" fn timeout(mut env: JNIEnv, service: JObject, _: i32, _: i32) {
    if let Ok(mut guard) = CURRENT.lock() {
        if let Some(run) = guard.as_mut() {
            run.cancel.store(true, Ordering::Release);
            run.service = None;
        }
    }
    stop(&mut env, &service);
}
extern "system" fn start(mut env: JNIEnv, service: JObject, _: JObject, _: i32, _: i32) -> i32 {
    let result = (|| -> Result<()> {
        let mut guard = CURRENT.lock().map_err(|_| "service")?;
        let title = if guard.as_ref().is_some_and(|r| r.analysis) {
            "Ассистент разбирает базу"
        } else {
            "Ассистент готовит ответ"
        };
        let n = notification(
            &mut env,
            &service,
            title,
            guard.as_ref().map(|r| &r.tap),
            true,
        )?;
        env.call_method(
            &service,
            "startForeground",
            "(ILandroid/app/Notification;)V",
            &[JValue::Int(WORK), JValue::Object(&n)],
        )?;
        // A fast response can arrive before Android delivers the start intent.
        if let Some(run) = guard.as_mut() {
            run.service = Some(env.new_global_ref(&service)?);
        } else {
            stop(&mut env, &service);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = env.exception_clear();
        stop(&mut env, &service);
        super::log_error();
    }
    2 // START_NOT_STICKY: never replay a private request.
}
fn register<'a>(env: &mut JNIEnv<'a>, a: &JObject) -> Result<JClass<'a>> {
    let loader = env
        .call_method(a, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
        .l()?;
    let name = env.new_string(CLASS)?;
    let class = JClass::from(
        env.call_method(
            loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&name)],
        )?
        .l()?,
    );
    env.register_native_methods(
        &class,
        &[
            NativeMethod {
                name: "onBind".into(),
                sig: "(Landroid/content/Intent;)Landroid/os/IBinder;".into(),
                fn_ptr: bind as *const () as *mut _,
            },
            NativeMethod {
                name: "onStartCommand".into(),
                sig: "(Landroid/content/Intent;II)I".into(),
                fn_ptr: start as *const () as *mut _,
            },
            NativeMethod {
                name: "onTimeout".into(),
                sig: "(II)V".into(),
                fn_ptr: timeout as *const () as *mut _,
            },
        ],
    )?;
    Ok(class)
}
pub fn dismiss(env: &mut JNIEnv, ctx: &JObject) {
    if let Ok(nm) = manager(env, ctx) {
        let _ = env.call_method(nm, "cancel", "(I)V", &[JValue::Int(DONE)]);
    }
    let _ = env.exception_clear();
}
impl Ticket {
    pub fn begin(
        env: &mut JNIEnv,
        a: &JObject,
        path: &Path,
        cancel: Arc<AtomicBool>,
        analysis: bool,
    ) -> Result<Self> {
        let mut current = CURRENT.lock().map_err(|_| "service")?;
        if current.is_some() {
            return Err("busy".into());
        }
        let class = register(env, a)?;
        let tap = open_reply(env, a)?;
        let app = env
            .call_method(
                a,
                "getApplicationContext",
                "()Landroid/content/Context;",
                &[],
            )?
            .l()?;
        let app = env.new_global_ref(app)?;
        let vm = env.get_java_vm()?;
        let intent = env.new_object(
            "android/content/Intent",
            "(Landroid/content/Context;Ljava/lang/Class;)V",
            &[JValue::Object(a), JValue::Object(&class)],
        )?;
        let target = env
            .call_method(
                a,
                "startForegroundService",
                "(Landroid/content/Intent;)Landroid/content/ComponentName;",
                &[JValue::Object(&intent)],
            )?
            .l()?;
        if target.is_null() {
            return Err("service".into());
        }
        *current = Some(Running {
            service: None,
            cancel,
            analysis,
            tap: tap.clone(),
        });
        drop(current);
        dismiss(env, a);
        if permission(env, a, path).is_err() {
            let _ = env.exception_clear();
        }
        Ok(Self {
            app,
            tap,
            vm,
            finished: false,
        })
    }
    // Only locally produced stages from full_analysis. Text deltas must never
    // be shown on the lock screen. Avoid replacing the foreground notification
    // before Android has promoted the service.
    pub fn stage(&self, status: &str) {
        let label = if status.starts_with("Все части готовы") {
            "Ассистент готовит сводку"
        } else if status.starts_with("Анализирую част") {
            status
        } else {
            return;
        };
        let Ok(guard) = CURRENT.lock() else { return };
        if !guard.as_ref().is_some_and(|r| r.service.is_some()) {
            return;
        }
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        let _ = self.post(&mut env, WORK, label);
        let _ = env.exception_clear();
    }
    fn post(&self, env: &mut JNIEnv, id: i32, label: &str) -> Result<()> {
        let app = self.app.as_obj();
        env.with_local_frame(32, |env| -> Result<()> {
            let n = notification(env, app, label, Some(&self.tap), id == WORK)?;
            let nm = manager(env, app)?;
            env.call_method(
                nm,
                "notify",
                "(ILandroid/app/Notification;)V",
                &[JValue::Int(id), JValue::Object(&n)],
            )?;
            Ok(())
        })
    }
    pub fn complete(mut self, success: bool) {
        self.finish(success);
    }
    fn finish(&mut self, success: bool) {
        if self.finished {
            return;
        }
        self.finished = true;
        let Ok(mut guard) = CURRENT.lock() else {
            return;
        };
        let Some(run) = guard.take() else { return };
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        if let Some(s) = run.service {
            stop(&mut env, s.as_obj());
        }
        let label = if run.cancel.load(Ordering::Acquire) {
            "Запрос остановлен"
        } else if success {
            "Ответ готов"
        } else {
            "Не удалось получить ответ"
        };
        let _ = self.post(&mut env, DONE, label);
        let _ = env.exception_clear();
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        self.finish(false);
    }
}
pub fn running() -> bool {
    CURRENT.lock().is_ok_and(|s| s.is_some())
}
