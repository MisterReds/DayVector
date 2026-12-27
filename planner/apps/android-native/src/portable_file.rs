//! One explicit local file in/out through public Android content APIs.
use super::Result;
use jni::{
    objects::{GlobalRef, JObject, JString, JValue},
    JNIEnv,
};
use planner_local_store::{PortableImport, Store, PORTABLE_LIMIT};
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::FromRawFd,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const JSON: &str = "application/json";
const JSON_VENDOR: &str = "application/vnd.dayvector.backup+json";
const TEXT: &str = "text/plain";
static READING: AtomicBool = AtomicBool::new(false);
static SAVING: AtomicBool = AtomicBool::new(false);

struct JobGuard(&'static AtomicBool);
impl JobGuard {
    fn acquire(flag: &'static AtomicBool) -> Result<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "Предыдущая операция ещё выполняется.")?;
        Ok(Self(flag))
    }
}
impl Drop for JobGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
pub enum Format {
    Snapshot,
    Text,
}
pub struct Import {
    result: Receiver<std::result::Result<(Format, PortableImport), &'static str>>,
    cancelled: GlobalRef,
    started: Instant,
}

fn string(env: &mut JNIEnv<'_>, value: JObject<'_>) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(env.get_string(&JString::from(value))?.into()))
}

pub(super) fn resolver<'a>(env: &mut JNIEnv<'a>, activity: &JObject<'_>) -> Result<JObject<'a>> {
    Ok(env
        .call_method(
            activity,
            "getContentResolver",
            "()Landroid/content/ContentResolver;",
            &[],
        )?
        .l()?)
}

impl Import {
    /// None means this launch belongs to a different feature, e.g. a mod.
    pub fn begin(env: &mut JNIEnv<'_>, activity: &JObject<'_>) -> Result<Option<Self>> {
        let intent = env
            .call_method(activity, "getIntent", "()Landroid/content/Intent;", &[])?
            .l()?;
        if intent.is_null() {
            return Ok(None);
        }
        let ty = env
            .call_method(&intent, "getType", "()Ljava/lang/String;", &[])?
            .l()?;
        let format = match string(env, ty)?.as_deref() {
            Some(JSON | JSON_VENDOR) => Format::Snapshot,
            Some(TEXT) => Format::Text,
            _ => return Ok(None),
        };
        let action = env
            .call_method(&intent, "getAction", "()Ljava/lang/String;", &[])?
            .l()?;
        let uri = match string(env, action)?.as_deref() {
            Some("android.intent.action.SEND") => {
                let key = env.new_string("android.intent.extra.STREAM")?;
                env.call_method(
                    &intent,
                    "getParcelableExtra",
                    "(Ljava/lang/String;)Landroid/os/Parcelable;",
                    &[JValue::Object(key.as_ref())],
                )?
                .l()?
            }
            Some("android.intent.action.VIEW") => env
                .call_method(&intent, "getData", "()Landroid/net/Uri;", &[])?
                .l()?,
            _ => return Ok(None),
        };
        verify_grant(env, activity, &intent, &uri)?;
        Self::from_uri(env, activity, &uri, format).map(Some)
    }
    pub(super) fn from_uri(
        env: &mut JNIEnv,
        activity: &JObject,
        uri: &JObject,
        format: Format,
    ) -> Result<Self> {
        let cache = cache_dir(env, activity)?;
        let deadline = Instant::now() + Duration::from_secs(9);
        let cancel = env.new_object("android/os/CancellationSignal", "()V", &[])?;
        let cancelled = env.new_global_ref(cancel)?;
        let worker_cancel = cancelled.clone();
        let uri = env.new_global_ref(uri)?;
        let r = resolver(env, activity)?;
        let r = env.new_global_ref(r)?;
        let vm = env.get_java_vm()?;
        let (sender, result) = mpsc::sync_channel(1);
        let guard = JobGuard::acquire(&READING)?;
        std::thread::Builder::new().name("dayvector-open-copy".into()).spawn(move || {
            let _guard = guard;
            let parsed = (|| -> Result<PortableImport> {
                let mut env = vm.attach_current_thread()?;
                if matches!(format,Format::Text) {
                    let name=super::chat_file::name(&mut env,r.as_obj(),uri.as_obj()).unwrap_or_default();
                    let _=env.exception_clear();
                    if name.rsplit_once('.').is_some_and(|(_,s)| matches!(s.to_ascii_lowercase().as_str(),"json"|"jsonl"|"dvmod"|"sqlite"|"zip"|"dvault")){
                        return Err("Expected a plain text list".into());
                    }
                }
                let mode = env.new_string("r")?;
                let desc = env.call_method(
                    r.as_obj(), "openFileDescriptor",
                    "(Landroid/net/Uri;Ljava/lang/String;Landroid/os/CancellationSignal;)Landroid/os/ParcelFileDescriptor;",
                    &[JValue::Object(uri.as_obj()), JValue::Object(mode.as_ref()), JValue::Object(worker_cancel.as_obj())],
                )?.l()?;
                let file = owned_file(&mut env, &desc)?;
                let (file,_)=crate::file_source::seekable(file,&cache,PORTABLE_LIMIT,deadline,&AtomicBool::new(false))?;
                let mut bytes = Vec::new();
                file.take((PORTABLE_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
                if bytes.len()>PORTABLE_LIMIT{return Err("Invalid input size".into())}
                match format {
                    Format::Snapshot => PortableImport::preview(&bytes),
                    Format::Text => PortableImport::preview_lines(&bytes),
                }
            })();
            let _ = sender.send(parsed.map(|p| (format, p)).map_err(|_| match format {
                Format::Snapshot => "Не удалось прочитать архив DayVector. Нужен JSON до 8 МБ.",
                Format::Text => "Не удалось прочитать список. Нужен TXT в UTF-8 до 8 МБ.",
            }));
        })?;
        Ok(Self {
            result,
            cancelled,
            started: Instant::now(),
        })
    }

    pub fn poll(
        &self,
        env: &mut JNIEnv<'_>,
    ) -> Option<std::result::Result<(Format, PortableImport), &'static str>> {
        match self.result.try_recv() {
            Ok(data) => Some(data),
            Err(TryRecvError::Disconnected) => Some(Err("Чтение файла прервано.")),
            Err(TryRecvError::Empty) if self.started.elapsed() >= Duration::from_secs(10) => {
                self.cancel(env);
                Some(Err(
                    "Файл не открылся вовремя. Попробуй локальную копию в «Загрузках».",
                ))
            }
            Err(TryRecvError::Empty) => None,
        }
    }

    pub fn cancel(&self, env: &mut JNIEnv<'_>) {
        if let Ok(vm) = env.get_java_vm() {
            let cancelled = self.cancelled.clone();
            let _ = std::thread::Builder::new()
                .name("dayvector-cancel-copy".into())
                .spawn(move || {
                    if let Ok(mut env) = vm.attach_current_thread() {
                        let _ = env.call_method(cancelled.as_obj(), "cancel", "()V", &[]);
                    }
                });
        }
    }
}

pub(super) fn owned_file(env: &mut JNIEnv<'_>, desc: &JObject<'_>) -> Result<File> {
    if desc.is_null() {
        return Err("No descriptor".into());
    }
    let fd = env.call_method(desc, "detachFd", "()I", &[])?.i()?;
    if fd < 0 {
        return Err("Invalid descriptor".into());
    }
    // ParcelFileDescriptor.detachFd transfers ownership exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub fn export_supported(env: &mut JNIEnv<'_>) -> Result<bool> {
    Ok(env
        .get_static_field("android/os/Build$VERSION", "SDK_INT", "I")?
        .i()?
        >= 29)
}

#[derive(Clone)]
pub struct Saved {
    pub name: String,
    pub uri: GlobalRef,
}
pub struct Export(Receiver<std::result::Result<Saved, &'static str>>);
impl Export {
    /// Called only after a separate confirmation of the public local location.
    pub fn begin(env: &mut JNIEnv<'_>, activity: &JObject<'_>, db: PathBuf) -> Result<Self> {
        if !export_supported(env)? {
            return Err("Сохранение копии доступно с Android 10.".into());
        }
        let r = resolver(env, activity)?;
        let r = env.new_global_ref(r)?;
        let vm = env.get_java_vm()?;
        let (sender, receiver) = mpsc::sync_channel(1);
        let guard = JobGuard::acquire(&SAVING)?;
        std::thread::Builder::new()
            .name("dayvector-save-copy".into())
            .spawn(move || {
                let _guard = guard;
                let result = (|| -> Result<Saved> {
                    // Open the live store read-only for export; no migrations or chmod.
                    let data = Store::export_existing_portable(&db)?;
                    let mut env = vm.attach_current_thread()?;
                    write_download(&mut env, r.as_obj(), &data)
                })();
                let _ = sender.send(result.map_err(|_| {
                    "Копия не сохранена. Проверь свободное место. Лимит архива 8 МБ."
                }));
            })?;
        Ok(Self(receiver))
    }

    pub fn poll(&self) -> Option<std::result::Result<Saved, &'static str>> {
        match self.0.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Disconnected) => Some(Err("Создание копии прервано.")),
            Err(TryRecvError::Empty) => None,
        }
    }
}

fn string_value(env: &mut JNIEnv<'_>, values: &JObject<'_>, key: &str, value: &str) -> Result<()> {
    let key = env.new_string(key)?;
    let value = env.new_string(value)?;
    env.call_method(
        values,
        "put",
        "(Ljava/lang/String;Ljava/lang/String;)V",
        &[JValue::Object(key.as_ref()), JValue::Object(value.as_ref())],
    )?;
    Ok(())
}
fn pending(env: &mut JNIEnv<'_>, values: &JObject<'_>, yes: bool) -> Result<()> {
    let key = env.new_string("is_pending")?;
    let value = env
        .call_static_method(
            "java/lang/Integer",
            "valueOf",
            "(I)Ljava/lang/Integer;",
            &[JValue::Int(i32::from(yes))],
        )?
        .l()?;
    env.call_method(
        values,
        "put",
        "(Ljava/lang/String;Ljava/lang/Integer;)V",
        &[JValue::Object(key.as_ref()), JValue::Object(&value)],
    )?;
    Ok(())
}

fn write_download(env: &mut JNIEnv<'_>, resolver: &JObject<'_>, bytes: &[u8]) -> Result<Saved> {
    let at = super::time::now();
    let stamp = super::time::format(at)?.replace(' ', "-").replace(':', "");
    let name = format!("dayvector-{stamp}{:02}.json", at.rem_euclid(60));
    let uri = save_download(
        env,
        resolver,
        &name,
        JSON,
        |file| Ok(file.write_all(bytes)?),
    )?;
    // Android may give the completed download a suffix in case of a collision.
    let name = match super::chat_file::name(env, resolver, uri.as_obj()) {
        Ok(actual) if !actual.is_empty() => actual,
        _ => {
            let _ = env.exception_clear();
            name
        }
    };
    Ok(Saved { name, uri })
}
pub(super) fn save_text(
    env: &mut JNIEnv<'_>,
    resolver: &JObject<'_>,
    name: &str,
    text: &str,
) -> Result<()> {
    save_download(env, resolver, name, "text/plain", |f| {
        Ok(f.write_all(text.as_bytes())?)
    })
    .map(|_| ())
}
pub(super) fn reopen_download(
    env: &mut JNIEnv,
    resolver: &JObject,
    uri: &GlobalRef,
) -> Result<File> {
    let mode = env.new_string("r")?;
    let desc = env
        .call_method(
            resolver,
            "openFileDescriptor",
            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
            &[JValue::Object(uri.as_obj()), JValue::Object(&mode)],
        )?
        .l()?;
    owned_file(env, &desc)
}
pub(super) fn save_download(
    env: &mut JNIEnv<'_>,
    resolver: &JObject<'_>,
    name: &str,
    mime: &str,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<GlobalRef> {
    let volume = env.new_string("external_primary")?;
    let downloads = env
        .call_static_method(
            "android/provider/MediaStore$Downloads",
            "getContentUri",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(volume.as_ref())],
        )?
        .l()?;
    let props = env.new_object("android/content/ContentValues", "()V", &[])?;
    string_value(env, &props, "_display_name", name)?;
    string_value(env, &props, "mime_type", mime)?;
    string_value(env, &props, "relative_path", "Download/DayVector/")?;
    pending(env, &props, true)?;
    let uri = env
        .call_method(
            resolver,
            "insert",
            "(Landroid/net/Uri;Landroid/content/ContentValues;)Landroid/net/Uri;",
            &[JValue::Object(&downloads), JValue::Object(&props)],
        )?
        .l()?;
    if uri.is_null() {
        return Err("Cannot create download".into());
    }
    let written = (|| -> Result<()> {
        let mode = env.new_string("w")?;
        let descriptor = env
            .call_method(
                resolver,
                "openFileDescriptor",
                "(Landroid/net/Uri;Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;",
                &[JValue::Object(&uri), JValue::Object(mode.as_ref())],
            )?
            .l()?;
        let mut file = owned_file(env, &descriptor)?;
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        let publish = env.new_object("android/content/ContentValues", "()V", &[])?;
        pending(env, &publish, false)?;
        let null = JObject::null();
        let n = env.call_method(
            resolver, "update",
            "(Landroid/net/Uri;Landroid/content/ContentValues;Ljava/lang/String;[Ljava/lang/String;)I",
            &[JValue::Object(&uri), JValue::Object(&publish), JValue::Object(&null), JValue::Object(&null)],
        )?.i()?;
        if n != 1 {
            return Err("Cannot make a completed download visible".into());
        }
        Ok(())
    })();
    if written.is_err() {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        let null = JObject::null();
        // Delete only the uncommitted document created by this action.
        let _ = env.call_method(
            resolver,
            "delete",
            "(Landroid/net/Uri;Ljava/lang/String;[Ljava/lang/String;)I",
            &[
                JValue::Object(&uri),
                JValue::Object(&null),
                JValue::Object(&null),
            ],
        );
    }
    written?;
    Ok(env.new_global_ref(uri)?)
}

pub(super) fn cache_dir(env: &mut JNIEnv, activity: &JObject) -> Result<PathBuf> {
    let dir = env
        .call_method(activity, "getCacheDir", "()Ljava/io/File;", &[])?
        .l()?;
    let path = env
        .call_method(&dir, "getAbsolutePath", "()Ljava/lang/String;", &[])?
        .l()?;
    Ok(PathBuf::from(
        string(env, path)?.ok_or("Нет временной папки.")?,
    ))
}

pub(super) fn verify_grant(
    env: &mut JNIEnv,
    activity: &JObject,
    intent: &JObject,
    uri: &JObject,
) -> Result<()> {
    if uri.is_null() || !env.is_instance_of(uri, "android/net/Uri")? {
        return Err("В «Файлах» поделись одним локальным файлом.".into());
    }
    // No intent-supplied path, HTTP handoff, raw file URI or third-party provider.
    // A local copy in Downloads works through the stock device files providers.
    let scheme = env
        .call_method(&uri, "getScheme", "()Ljava/lang/String;", &[])?
        .l()?;
    let authority = env
        .call_method(&uri, "getAuthority", "()Ljava/lang/String;", &[])?
        .l()?;
    if string(env, scheme)?.as_deref() != Some("content")
        || !matches!(
            string(env, authority)?.as_deref(),
            Some(
                "media"
                    | "com.android.externalstorage.documents"
                    | "com.android.providers.downloads.documents"
                    | "com.android.providers.media.documents"
            )
        )
    {
        return Err("Сохрани файл в «Загрузки» и поделись локальной копией через «Файлы».".into());
    }
    verify_selection(env, activity, intent, uri)
}

// DocumentsUI can serve one explicitly picked item from a cloud provider.
// Unsolicited VIEW/SEND intents must still pass the authority allowlist above.
pub(super) fn verify_selection(
    env: &mut JNIEnv,
    activity: &JObject,
    intent: &JObject,
    uri: &JObject,
) -> Result<()> {
    if uri.is_null() || !env.is_instance_of(uri, "android/net/Uri")? {
        return Err("Не выбран документ.".into());
    }
    let scheme = env
        .call_method(uri, "getScheme", "()Ljava/lang/String;", &[])?
        .l()?;
    if string(env, scheme)?.as_deref() != Some("content") {
        return Err("Нужен доступ к документу из системного диалога.".into());
    }
    let pid = env
        .call_static_method("android/os/Process", "myPid", "()I", &[])?
        .i()?;
    let uid = env
        .call_static_method("android/os/Process", "myUid", "()I", &[])?
        .i()?;
    let flags = env.call_method(&intent, "getFlags", "()I", &[])?.i()?;
    let granted = env
        .call_method(
            activity,
            "checkUriPermission",
            "(Landroid/net/Uri;III)I",
            &[
                JValue::Object(uri),
                JValue::Int(pid),
                JValue::Int(uid),
                JValue::Int(1),
            ],
        )?
        .i()?;
    if flags & 1 == 0 || granted != 0 {
        return Err("Приложение «Файлы» не передало право чтения выбранного файла.".into());
    }
    Ok(())
}
