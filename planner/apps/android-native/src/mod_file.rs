use super::Result;
use jni::{
    objects::{GlobalRef, JObject, JString, JValue},
    JNIEnv,
};
use planner_mod_contract::{ModPackage, HOST_API, MAX_PACKAGE_BYTES};
use std::{
    fs::File,
    io::Read,
    os::fd::FromRawFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

static BUSY: AtomicBool = AtomicBool::new(false);

struct ReaderGuard;
impl Drop for ReaderGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

pub struct Import {
    result: Receiver<std::result::Result<ModPackage, &'static str>>,
    cancel: GlobalRef,
    started: Instant,
}

impl Import {
    pub fn begin(env: &mut JNIEnv<'_>, activity: &JObject<'_>) -> Result<Option<Self>> {
        let intent = env
            .call_method(activity, "getIntent", "()Landroid/content/Intent;", &[])?
            .l()?;
        if intent.is_null() {
            return Ok(None);
        }
        let action = JString::from(
            env.call_method(&intent, "getAction", "()Ljava/lang/String;", &[])?
                .l()?,
        );
        if action.is_null() {
            return Ok(None);
        }
        let action: String = env.get_string(&action)?.into();
        let uri = match action.as_str() {
            "android.intent.action.SEND" => {
                let name = env.new_string("android.intent.extra.STREAM")?;
                env.call_method(
                    &intent,
                    "getParcelableExtra",
                    "(Ljava/lang/String;)Landroid/os/Parcelable;",
                    &[JValue::Object(name.as_ref())],
                )?
                .l()?
            }
            "android.intent.action.VIEW" => env
                .call_method(&intent, "getData", "()Landroid/net/Uri;", &[])?
                .l()?,
            _ => return Ok(None),
        };
        if (env.call_method(&intent, "getFlags", "()I", &[])?.i()? & 1) == 0 {
            return Err("Android не передал право на чтение файла.".into());
        }
        if uri.is_null() || !env.is_instance_of(&uri, "android/net/Uri")? {
            return Err("Выбери один файл .dvmod в приложении «Файлы».".into());
        }
        let scheme = JString::from(
            env.call_method(&uri, "getScheme", "()Ljava/lang/String;", &[])?
                .l()?,
        );
        if scheme.is_null() || env.get_string(&scheme)?.to_str()? != "content" {
            return Err("Принимается только файл, которым поделился Android.".into());
        }
        let cancel = env.new_object("android/os/CancellationSignal", "()V", &[])?;
        let cancel = env.new_global_ref(cancel)?;
        let worker_cancel = cancel.clone();
        let uri = env.new_global_ref(uri)?;
        let resolver = env
            .call_method(
                activity,
                "getContentResolver",
                "()Landroid/content/ContentResolver;",
                &[],
            )?
            .l()?;
        let resolver = env.new_global_ref(resolver)?;
        let vm = env.get_java_vm()?;
        let (sender, result) = mpsc::sync_channel(1);
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "Дождись завершения чтения предыдущего файла.")?;
        let guard = ReaderGuard;
        std::thread::Builder::new().name("dayvector-import".into()).spawn(move || {
            let _guard=guard;
            let data=(||->Result<ModPackage>{
                let mut env=vm.attach_current_thread()?;
                let mode=env.new_string("r")?;
                let desc=env.call_method(resolver.as_obj(),"openFileDescriptor",
                    "(Landroid/net/Uri;Ljava/lang/String;Landroid/os/CancellationSignal;)Landroid/os/ParcelFileDescriptor;",
                    &[JValue::Object(uri.as_obj()),JValue::Object(mode.as_ref()),JValue::Object(worker_cancel.as_obj())])?.l()?;
                if desc.is_null() {return Err("No descriptor".into());}
                let fd=env.call_method(&desc,"detachFd","()I",&[])?.i()?;
                if fd<0 {return Err("Invalid descriptor".into());}
                // detachFd transfers ownership of this fd to this native caller.
                let handle=unsafe{File::from_raw_fd(fd)};
                let metadata=handle.metadata()?;
                if !metadata.is_file() || metadata.len()>MAX_PACKAGE_BYTES as u64 {
                    return Err("Unsupported asset".into());
                }
                let mut bytes=Vec::new();
                handle.take((MAX_PACKAGE_BYTES+1) as u64).read_to_end(&mut bytes)?;
                ModPackage::read(&bytes,&HOST_API).map_err(|_|"Malformed package".into())
            })();
            let _=sender.send(data.map_err(|_|"Не удалось открыть пакет .dvmod. Проверь файл или сохрани его в память телефона."));
        })?;
        Ok(Some(Self {
            result,
            cancel,
            started: Instant::now(),
        }))
    }

    pub fn poll(
        &self,
        env: &mut JNIEnv<'_>,
    ) -> Option<std::result::Result<ModPackage, &'static str>> {
        match self.result.try_recv() {
            Ok(data) => Some(data),
            Err(TryRecvError::Disconnected) => Some(Err("Чтение пакета прервано.")),
            Err(TryRecvError::Empty) if self.started.elapsed() >= Duration::from_secs(10) => {
                self.cancel(env);
                Some(Err("Пакет не открылся вовремя. Попробуй локальную копию."))
            }
            Err(TryRecvError::Empty) => None,
        }
    }

    pub fn cancel(&self, env: &mut JNIEnv<'_>) {
        // ContentResolver may supply a remote provider; never make its
        // CancellationSignal binder call directly on the main thread.
        if let Ok(vm) = env.get_java_vm() {
            let cancel = self.cancel.clone();
            let _ = std::thread::Builder::new()
                .name("dayvector-cancel".into())
                .spawn(move || {
                    if let Ok(mut env) = vm.attach_current_thread() {
                        let _ = env.call_method(cancel.as_obj(), "cancel", "()V", &[]);
                    }
                });
        }
    }
}
