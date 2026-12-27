#[path = "back.rs"]
mod back;
#[path = "camera_ndk.rs"]
mod camera_ndk;
#[path = "camera_image.rs"]
mod camera_image;
#[path = "vault_file.rs"]
mod vault_file;
#[path = "alarms.rs"]
mod alarms;
#[path = "background.rs"]
mod background;
#[path="chat_file.rs"]
mod chat_file;
#[path = "grid.rs"]
mod grid;
#[path = "mod_file.rs"]
mod mod_file;
#[path = "picker.rs"]
mod picker;
#[path = "portable_file.rs"]
mod portable_file;
#[path = "screens.rs"]
mod screens;
#[path = "sync_credentials.rs"]
mod sync_credentials;
#[path = "sync_worker.rs"]
mod sync_worker;
#[path = "time.rs"]
mod time;
use jni::{
    objects::{GlobalRef, JObject, JValue},
    JNIEnv,
};
use libc::{c_char, c_int, c_void};
use ndk_sys::{ALooper, ANativeActivity};
use planner_local_store::Store;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
    ptr::NonNull,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[link(name = "log")]
extern "C" {
    fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

fn local_activity<'a>(env: &JNIEnv<'a>, clazz: jni::sys::jobject) -> Result<JObject<'a>> {
    let raw = env.get_native_interface();
    let new_local = unsafe { (**raw).NewLocalRef }.ok_or("JNI NewLocalRef unavailable")?;
    let object = unsafe { JObject::from_raw(new_local(raw, clazz)) };
    if object.is_null() {
        return Err("Activity reference is unavailable".into());
    }
    Ok(object)
}

fn log_error() {
    // UI/database text and user data are never written to logcat.
    unsafe {
        __android_log_write(
            6,
            c"TaktDnya".as_ptr(),
            c"Native UI operation failed".as_ptr(),
        );
    }
}

struct State {
    back: std::rc::Rc<back::Window>,
    reminder_revision: u64,
    activity: NonNull<ANativeActivity>,
    activity_object: GlobalRef,
    looper: NonNull<ALooper>,
    timer: OwnedFd,
    store: Store,
    ui: screens::Ui,
    file_import: Option<mod_file::Import>,
}

impl State {
    unsafe fn create(activity: NonNull<ANativeActivity>) -> Result<Box<Self>> {
        let raw = unsafe { activity.as_ref() };
        let mut env = unsafe { JNIEnv::from_raw(raw.env)? };
        let object = local_activity(&env, raw.clazz)?;
        chat_file::bind_result(&mut env, &object)?;
        let window = env
            .call_method(&object, "getWindow", "()Landroid/view/Window;", &[])?
            .l()?;
        let null_obj = JObject::null();
        let null = JValue::Object(&null_obj);
        env.call_method(
            &window,
            "takeSurface",
            "(Landroid/view/SurfaceHolder$Callback2;)V",
            &[null],
        )?;
        env.call_method(
            &window,
            "takeInputQueue",
            "(Landroid/view/InputQueue$Callback;)V",
            &[null],
        )?;

        let path: String = {
            let Some(path) = NonNull::new(raw.internalDataPath.cast_mut()) else {
                return Err("Internal storage is unavailable".into());
            };
            unsafe { std::ffi::CStr::from_ptr(path.as_ptr()) }
                .to_str()?
                .into()
        };
        let looper = NonNull::new(unsafe { ndk_sys::ALooper_forThread() })
            .ok_or("UI looper is unavailable")?;
        let fd = unsafe {
            libc::timerfd_create(
                libc::CLOCK_MONOTONIC,
                libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let internal = PathBuf::from(path);
        let mut state = Box::new(Self {
            back: back::Window::bind(&mut env, &object)?,
            reminder_revision:0,
            activity,
            looper,
            timer: unsafe { OwnedFd::from_raw_fd(fd) },
            activity_object: env.new_global_ref(&object)?,
            store: Store::open(&internal.join("planner.sqlite3"))?,
            ui: screens::Ui::with_private_dir(internal),
            file_import: None,
        });
        let page = if let Some(id) = alarms::opened(&mut env, &object, &state.store)? {
            screens::Page::Card(Some(id))
        } else if chat_file::is_chat(&mut env,&object)? {
            match chat_file::shared_text(&mut env,&object) {
                Ok(Some(text)) => state.ui.open_chat_text(text),
                other => {
                    if other.is_err(){let _=env.exception_clear();}
                    let input=chat_file::start(&mut env,&object);
                    if input.is_err(){let _=env.exception_clear();}
                    state.ui.open_chat_file(input);
                }
            }
            screens::Page::Chat
        }else{match portable_file::Import::begin(&mut env, &object) {
            Ok(Some(reader)) => {
                state.ui.receive_transfer(Ok(reader));
                screens::Page::Transfer
            }
            Err(why) => {
                let message = if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                    "Не удалось открыть файл. Поделись локальной копией из «Загрузок».".to_owned()
                } else {
                    why.to_string()
                };
                state.ui.receive_transfer(Err(message));
                screens::Page::Transfer
            }
            Ok(None) => match mod_file::Import::begin(&mut env, &object) {
                Ok(Some(file)) => {
                    state.file_import = Some(file);
                    state.ui.import_start();
                    screens::Page::Mods
                }
                Ok(None) => state.ui.reconnect_chat(),
                Err(_) => {
                    if env.exception_check().unwrap_or(false) {
                        let _ = env.exception_clear();
                    }
                    state.ui.imported(Err(
                        "Не удалось открыть файл. Поделись локальным пакетом .dvmod.",
                    ));
                    screens::Page::Mods
                }
            },
        }};
        state.ui.show(&mut env, &object, &state.store, page)?;
        Ok(state)
    }

    fn arm(&self, active: bool) {
        let ns = if active { 100_000_000 } else { 0 };
        let period = libc::timespec {
            tv_sec: 0,
            tv_nsec: ns,
        };
        let spec = libc::itimerspec {
            it_interval: period,
            it_value: period,
        };
        // NativeActivity only arms the UI check while this window is resumed.
        if unsafe { libc::timerfd_settime(self.timer.as_raw_fd(), 0, &spec, std::ptr::null_mut()) }
            != 0
        {
            log_error();
        }
    }
}

unsafe extern "C" fn dispatch(fd: c_int, _events: c_int, data: *mut c_void) -> c_int {
    let state = unsafe { &mut *data.cast::<State>() };
    let mut count: u64 = 0;
    if unsafe { libc::read(fd, (&mut count as *mut u64).cast(), 8) } != 8 {
        return 1;
    }
    let Ok(mut env) = (unsafe { JNIEnv::from_raw(state.activity.as_ref().env) }) else {
        return 1;
    };
    let result = env.with_local_frame(64, |env| -> Result<()> {
        if let Some(outcome) = state.file_import.as_ref().and_then(|file| file.poll(env)) {
            state.file_import = None;
            state.ui.imported(outcome);
            state.ui.show(
                env,
                state.activity_object.as_obj(),
                &state.store,
                screens::Page::Mods,
            )?;
        }
        if state.back.take() {
            state.ui.system_back(env, state.activity_object.as_obj(), &mut state.store)?;
        } else {
            state.ui.tick(env, state.activity_object.as_obj(), &mut state.store)?;
        }
        let rev=planner_local_store::reminders::revision();
        if state.reminder_revision!=rev{
            state.reminder_revision=rev;
            alarms::refresh(env,state.activity_object.as_obj())?;
        }
        Ok(())
    });
    if result.is_err() {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        log_error();
    }
    1
}

unsafe extern "C" fn resume(activity: *mut ANativeActivity) {
    if let Some(s) = unsafe { (*activity).instance.cast::<State>().as_mut() } {
        s.reminder_revision=0;
        if let Ok(mut env)=unsafe{JNIEnv::from_raw((*activity).env)}{
            if env.with_local_frame(32,|env|s.ui.permission_label(env,s.activity_object.as_obj())).is_err(){let _=env.exception_clear();}
        }
        s.arm(true);
    }
}
unsafe extern "C" fn pause(activity: *mut ANativeActivity) {
    if let Some(s) = unsafe { (*activity).instance.cast::<State>().as_mut() } {
        s.arm(false);
        s.ui.stop_camera();
        s.ui.stop_voice();
        if let Ok(mut env) = unsafe { JNIEnv::from_raw((*activity).env) } {
            if env.with_local_frame(32, |env| s.ui.checkpoint(env,&s.store)).is_err() {
                let _ = env.exception_clear();
                log_error();
            }
        }
    }
}
unsafe extern "C" fn destroy(activity: *mut ANativeActivity) {
    let raw = unsafe { &mut *activity };
    let data = std::mem::replace(&mut raw.instance, std::ptr::null_mut());
    if !data.is_null() {
        let mut state = unsafe { Box::from_raw(data.cast::<State>()) };
        state.ui.park_chat();
        state.arm(false);
        if let Ok(mut env) = unsafe { JNIEnv::from_raw(raw.env) } {
            if state.back.close(&mut env).is_err(){let _=env.exception_clear();}
            state.ui.close_transfer(&mut env);
            if let Some(file) = state.file_import.as_ref() {
                file.cancel(&mut env);
            }
        }
        unsafe {
            ndk_sys::ALooper_removeFd(state.looper.as_ptr(), state.timer.as_raw_fd());
        }
    }
}

/// # Safety
/// Android calls this synchronously on the NativeActivity UI thread.
#[no_mangle]
pub unsafe extern "C" fn ANativeActivity_onCreate(
    activity: *mut ANativeActivity,
    _saved: *mut c_void,
    _len: usize,
) {
    let Some(activity_ptr) = NonNull::new(activity) else {
        return;
    };
    let state = match unsafe { State::create(activity_ptr) } {
        Ok(state) => state,
        Err(_) => {
            if let Ok(mut env) = unsafe { JNIEnv::from_raw((*activity).env) } {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                let _ = screens::fatal(&mut env, unsafe { (*activity).clazz });
            }
            log_error();
            return;
        }
    };
    let data = Box::into_raw(state);
    let state = unsafe { &*data };
    let added = unsafe {
        ndk_sys::ALooper_addFd(
            state.looper.as_ptr(),
            state.timer.as_raw_fd(),
            -2,
            ndk_sys::ALOOPER_EVENT_INPUT as i32,
            Some(dispatch),
            data.cast(),
        )
    };
    if added != 1 {
        unsafe {
            drop(Box::from_raw(data));
        }
        log_error();
        return;
    }
    let activity = unsafe { &mut *activity };
    activity.instance = data.cast();
    let callbacks = unsafe { &mut *activity.callbacks };
    callbacks.onResume = Some(resume);
    callbacks.onPause = Some(pause);
    callbacks.onDestroy = Some(destroy);
}
