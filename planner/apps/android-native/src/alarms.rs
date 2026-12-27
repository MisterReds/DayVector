//! One system alarm for the next local occurrence. No timers or long-running
//! service. The receiver can be the first component created by Android.
use super::{time, Result};
use jni::{
    objects::{GlobalRef, JObject, JString, JValue},
    JNIEnv,
};
use planner_local_store::{reminders::Alert, Store};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
const CLASS: &str = "org.misterreds.dayvector.ReminderReceiver";
const ACTIVITY: &str = "org.misterreds.dayvector.DocumentActivity";
const WAKE: &str = "org.misterreds.dayvector.ALERT";
const OPEN: &str = "org.misterreds.dayvector.TASK.";
const LATER: &str = "org.misterreds.dayvector.SNOOZE.";
const CHANNEL: &str = "tasks.v1";
const TAG_ID: i32 = 901;
static LOCK: Mutex<()> = Mutex::new(());
static FAILED: AtomicBool = AtomicBool::new(false);

fn object<'a>(env: &mut JNIEnv<'a>, ctx: &JObject, name: &str, sig: &str) -> Result<JObject<'a>> {
    Ok(env.call_method(ctx, name, sig, &[])?.l()?)
}
fn string(env: &mut JNIEnv, value: JObject) -> Result<String> {
    if value.is_null() {
        return Ok(String::new());
    }
    let j = JString::from(value);
    let text: String = env.get_string(&j)?.into();
    Ok(text)
}
fn service<'a>(env: &mut JNIEnv<'a>, ctx: &JObject, name: &str) -> Result<JObject<'a>> {
    let name = env.new_string(name)?;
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
fn exact(env: &mut JNIEnv, am: &JObject) -> Result<bool> {
    Ok(sdk(env)? < 31
        || env
            .call_method(am, "canScheduleExactAlarms", "()Z", &[])?
            .z()?)
}
fn enabled(env: &mut JNIEnv, nm: &JObject) -> Result<bool> {
    if !env
        .call_method(nm, "areNotificationsEnabled", "()Z", &[])?
        .z()?
    {
        return Ok(false);
    }
    let id = env.new_string(CHANNEL)?;
    let channel = env
        .call_method(
            nm,
            "getNotificationChannel",
            "(Ljava/lang/String;)Landroid/app/NotificationChannel;",
            &[JValue::Object(&id)],
        )?
        .l()?;
    Ok(channel.is_null() || env.call_method(channel, "getImportance", "()I", &[])?.i()? != 0)
}
pub fn status(env: &mut JNIEnv, a: &JObject) -> Result<(&'static str, bool)> {
    let nm = service(env, a, "notification")?;
    if !enabled(env, &nm)? {
        return Ok(("Разрешить уведомления в Android", true));
    }
    let am = service(env, a, "alarm")?;
    if !exact(env, &am)? {
        return Ok(("Возможна задержка · Разрешить точное время", true));
    }
    if FAILED.load(Ordering::Acquire) {
        return Ok(("Сбой напоминаний · Повторить", true));
    }
    Ok(("Уведомления включены · Точное время", false))
}
pub fn settings(env: &mut JNIEnv, a: &JObject, ask: bool) -> Result<()> {
    let nm = service(env, a, "notification")?;
    let allowed = enabled(env, &nm)?;
    if ask {
        if !allowed && sdk(env)? >= 33 {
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
                let permissions = env.new_object_array(1, "java/lang/String", &name)?;
                env.call_method(
                    a,
                    "requestPermissions",
                    "([Ljava/lang/String;I)V",
                    &[JValue::Object(&permissions), JValue::Int(TAG_ID)],
                )?;
            }
        }
        return Ok(());
    }
    let am = service(env, a, "alarm")?;
    let precise = exact(env, &am)?;
    if allowed && precise && FAILED.load(Ordering::Acquire) {
        return refresh(env, a);
    }
    let action = env.new_string(if allowed && !precise {
        "android.settings.REQUEST_SCHEDULE_EXACT_ALARM"
    } else {
        "android.settings.APP_NOTIFICATION_SETTINGS"
    })?;
    let intent = env.new_object(
        "android/content/Intent",
        "(Ljava/lang/String;)V",
        &[JValue::Object(&action)],
    )?;
    let package = object(env, a, "getPackageName", "()Ljava/lang/String;")?;
    if allowed && !precise {
        let name = string(env, package)?;
        let data = env.new_string(format!("package:{name}"))?;
        let uri = env
            .call_static_method(
                "android/net/Uri",
                "parse",
                "(Ljava/lang/String;)Landroid/net/Uri;",
                &[JValue::Object(&data)],
            )?
            .l()?;
        env.call_method(
            &intent,
            "setData",
            "(Landroid/net/Uri;)Landroid/content/Intent;",
            &[JValue::Object(&uri)],
        )?;
    } else {
        let key = env.new_string("android.provider.extra.APP_PACKAGE")?;
        env.call_method(
            &intent,
            "putExtra",
            "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&key), JValue::Object(&package)],
        )?;
    }
    env.call_method(
        a,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&intent)],
    )?;
    Ok(())
}
fn pending<'a>(
    env: &mut JNIEnv<'a>,
    ctx: &JObject,
    action: &str,
    open: bool,
) -> Result<JObject<'a>> {
    let key = env.new_string(action)?;
    let intent = env.new_object(
        "android/content/Intent",
        "(Ljava/lang/String;)V",
        &[JValue::Object(&key)],
    )?;
    let class = env.new_string(if open { ACTIVITY } else { CLASS })?;
    env.call_method(
        &intent,
        "setClassName",
        "(Landroid/content/Context;Ljava/lang/String;)Landroid/content/Intent;",
        &[JValue::Object(ctx), JValue::Object(&class)],
    )?;
    if open {
        env.call_method(
            &intent,
            "addFlags",
            "(I)Landroid/content/Intent;",
            &[JValue::Int(0x10000000)],
        )?;
    }
    Ok(env
        .call_static_method(
            "android/app/PendingIntent",
            if open { "getActivity" } else { "getBroadcast" },
            "(Landroid/content/Context;ILandroid/content/Intent;I)Landroid/app/PendingIntent;",
            &[
                JValue::Object(ctx),
                JValue::Int(TAG_ID),
                JValue::Object(&intent),
                JValue::Int(0x04000000),
            ],
        )?
        .l()?)
}
fn arm(env: &mut JNIEnv, ctx: &JObject, next: Option<i64>) -> Result<()> {
    let am = service(env, ctx, "alarm")?;
    let alarm = pending(env, ctx, WAKE, false)?;
    if let Some(next) = next {
        let when = next
            .max(time::now() + 1)
            .checked_mul(1000)
            .ok_or("Неверная дата")?;
        let args = [JValue::Int(0), JValue::Long(when), JValue::Object(&alarm)];
        let sig = "(IJLandroid/app/PendingIntent;)V";
        if exact(env, &am)? {
            if env
                .call_method(&am, "setExactAndAllowWhileIdle", sig, &args)
                .is_ok()
            {
                return Ok(());
            }
            // Access might have been revoked between the check and the call.
            env.exception_clear()?;
        }
        env.call_method(&am, "setAndAllowWhileIdle", sig, &args)?;
    } else {
        env.call_method(
            &am,
            "cancel",
            "(Landroid/app/PendingIntent;)V",
            &[JValue::Object(&alarm)],
        )?;
    }
    Ok(())
}
fn post(env: &mut JNIEnv, ctx: &JObject, nm: &JObject, e: &Alert) -> Result<()> {
    let id = env.new_string(CHANNEL)?;
    let name = env.new_string("Напоминания о задачах")?;
    let channel = env.new_object(
        "android/app/NotificationChannel",
        "(Ljava/lang/String;Ljava/lang/CharSequence;I)V",
        &[JValue::Object(&id), JValue::Object(&name), JValue::Int(4)],
    )?;
    env.call_method(
        nm,
        "createNotificationChannel",
        "(Landroid/app/NotificationChannel;)V",
        &[JValue::Object(&channel)],
    )?;
    let b = env.new_object(
        "android/app/Notification$Builder",
        "(Landroid/content/Context;Ljava/lang/String;)V",
        &[JValue::Object(ctx), JValue::Object(&id)],
    )?;
    let title = env.new_string(e.title.chars().take(180).collect::<String>())?;
    let label = if e.deadline {
        "Срок"
    } else {
        "Начало"
    };
    let text = env.new_string(format!("{label} · {}", time::format(e.anchor)?))?;
    let category = env.new_string("reminder")?;
    let tap = pending(env, ctx, &format!("{OPEN}{}", e.id), true)?;
    let later = pending(env, ctx, &format!("{LATER}{}.{}", e.id, e.due), false)?;
    let icon = env
        .get_static_field("android/R$drawable", "ic_lock_idle_alarm", "I")?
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
        JValue::Object(&text),
    )?;
    set(
        "setCategory",
        "Ljava/lang/String;",
        JValue::Object(&category),
    )?;
    set(
        "setContentIntent",
        "Landroid/app/PendingIntent;",
        JValue::Object(&tap),
    )?;
    set("setAutoCancel", "Z", JValue::Bool(1))?;
    set("setOnlyAlertOnce", "Z", JValue::Bool(1))?;
    set("setVisibility", "I", JValue::Int(0))?;
    let delay = env.new_string("Отложить на 10 мин")?;
    env.call_method(
        &b,
        "addAction",
        "(ILjava/lang/CharSequence;Landroid/app/PendingIntent;)Landroid/app/Notification$Builder;",
        &[
            JValue::Int(icon),
            JValue::Object(&delay),
            JValue::Object(&later),
        ],
    )?;
    let notification = object(env, &b, "build", "()Landroid/app/Notification;")?;
    let tag = env.new_string(format!("task.{}", e.id))?;
    env.call_method(
        nm,
        "notify",
        "(Ljava/lang/String;ILandroid/app/Notification;)V",
        &[
            JValue::Object(&tag),
            JValue::Int(TAG_ID),
            JValue::Object(&notification),
        ],
    )?;
    Ok(())
}
fn reconcile(env: &mut JNIEnv, ctx: &JObject, snooze: Option<(i64, i64)>) -> Result<()> {
    let _guard = LOCK.lock().map_err(|_| "scheduler")?;
    let dir = object(env, ctx, "getFilesDir", "()Ljava/io/File;")?;
    let path = object(env, &dir, "getAbsolutePath", "()Ljava/lang/String;")?;
    let mut store = Store::open(&PathBuf::from(string(env, path)?).join("planner.sqlite3"))?;
    let now = time::now();
    let schedule = store.reminders(now, snooze)?;
    let nm = service(env, ctx, "notification")?;
    for id in schedule.cancel {
        env.with_local_frame(8, |env| -> Result<()> {
            let tag = env.new_string(format!("task.{id}"))?;
            env.call_method(
                &nm,
                "cancel",
                "(Ljava/lang/String;I)V",
                &[JValue::Object(&tag), JValue::Int(TAG_ID)],
            )?;
            Ok(())
        })?;
    }
    if schedule.ready.is_empty() || !enabled(env, &nm)? {
        return arm(env, ctx, schedule.next);
    }
    // Keep a retry if Android kills the process between notify and ACK.
    arm(
        env,
        ctx,
        Some(schedule.next.unwrap_or(i64::MAX).min(now + 90)),
    )?;
    for e in &schedule.ready {
        env.with_local_frame(48, |env| post(env, ctx, &nm, e))?;
    }
    let next = store.acknowledge_reminders(&schedule.ready, now)?;
    arm(env, ctx, next)
}
fn action(env: &mut JNIEnv, intent: &JObject) -> Result<String> {
    let value = object(env, intent, "getAction", "()Ljava/lang/String;")?;
    string(env, value)
}
pub fn opened(env: &mut JNIEnv, a: &JObject, store: &Store) -> Result<Option<String>> {
    let intent = object(env, a, "getIntent", "()Landroid/content/Intent;")?;
    if intent.is_null() {
        return Ok(None);
    }
    let value = action(env, &intent)?;
    if let Some(id) = value.strip_prefix(OPEN).and_then(|s| s.parse().ok()) {
        return store.reminder_task(id);
    }
    Ok(None)
}

fn spawn(
    env: &mut JNIEnv,
    ctx: &JObject,
    receiver: Option<&JObject>,
    snooze: Option<(i64, i64)>,
) -> Result<()> {
    let app = object(
        env,
        ctx,
        "getApplicationContext",
        "()Landroid/content/Context;",
    )?;
    let app = env.new_global_ref(app)?;
    let vm = env.get_java_vm()?;
    let pending = if let Some(receiver) = receiver {
        let r = object(
            env,
            receiver,
            "goAsync",
            "()Landroid/content/BroadcastReceiver$PendingResult;",
        )?;
        if r.is_null() {
            None
        } else {
            Some(env.new_global_ref(r)?)
        }
    } else {
        None
    };
    let ticket = pending.clone();
    let work = std::thread::Builder::new()
        .name("dayvector-alarm".into())
        .spawn(move || {
            if let Ok(mut env) = vm.attach_current_thread() {
                let result = env.with_local_frame(96, |env| reconcile(env, app.as_obj(), snooze));
                FAILED.store(result.is_err(), Ordering::Release);
                if result.is_err() {
                    let _ = env.exception_clear();
                    super::log_error();
                    let _ = arm(&mut env, app.as_obj(), Some(time::now() + 300));
                    let _ = env.exception_clear();
                }
                finish(&mut env, ticket);
            }
        });
    if let Err(e) = work {
        finish(env, pending);
        return Err(e.into());
    }
    Ok(())
}
fn finish(env: &mut JNIEnv, p: Option<GlobalRef>) {
    if let Some(obj) = p {
        let _ = env.call_method(obj.as_obj(), "finish", "()V", &[]);
        let _ = env.exception_clear();
    }
}
pub fn refresh(env: &mut JNIEnv, ctx: &JObject) -> Result<()> {
    spawn(env, ctx, None, None)
}

/// Loaded by the fixed ReminderReceiver class initializer, including cold boot.
#[no_mangle]
pub extern "system" fn Java_org_misterreds_dayvector_ReminderReceiver_onReceive(
    mut env: JNIEnv,
    receiver: JObject,
    ctx: JObject,
    intent: JObject,
) {
    let name = action(&mut env, &intent).unwrap_or_default();
    let snooze = name
        .strip_prefix(LATER)
        .and_then(|s| s.split_once('.'))
        .and_then(|(id, due)| Some((id.parse().ok()?, due.parse().ok()?)));
    if spawn(&mut env, &ctx, Some(&receiver), snooze).is_err() {
        let _ = env.exception_clear();
        super::log_error();
    }
}
