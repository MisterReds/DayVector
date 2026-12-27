//! An explicit, reviewable two-way exchange with one SAF tree. Only the
//! selected tree and DayVectorSync document names are used. No directory paths,
//! server tokens or provider URLs supplied by a chat can enter this flow.
use super::super::{sync_credentials::Sealed, time};
use super::*;
use planner_local_store::{FolderCatalog, FolderMark, FolderPlan};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::Mutex};
use zeroize::Zeroize;

const CONTRACT: &str = "android/provider/DocumentsContract";
const ACCESS: &str =
    "Не удалось открыть папку. Проверь доступ и подключение к облаку или выбери обмен файлами.";
const LOCKED: &str = "Доступ к папке изменился. Отключи её и подключи заново.";
const PENDING: &str = "В папке ещё есть незагруженные изменения. Подожди и повтори сверку.";
const PARTIAL:&str="Изменения сохранены на телефоне. Не удалось опубликовать проверенный файл в папке. Повтори сверку или передай изменения отдельным файлом.";
const RACE: &str = "Во время просмотра папка изменилась. Повтори сверку.";
const MAX_DOCS: usize = 8192;
const NAME: &str = "folder-link.v1";
static BUSY: Mutex<()> = Mutex::new(());
type Listing = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    uri: String,
    password: String,
    mark: FolderMark,
}
impl Drop for Link {
    fn drop(&mut self) {
        self.password.zeroize();
        self.uri.zeroize();
    }
}
pub struct Pending {
    root: Document,
    db: PathBuf,
    secret: Secret,
    link: Option<FolderMark>,
    pub title: String,
    pub plan: FolderPlan,
}
fn saved(db: &Path) -> PathBuf {
    db.with_file_name(NAME)
}
pub fn paired(dir: &Path) -> bool {
    dir.join(NAME).is_file()
}

// Opt-in is deliberately separate from the wrapped link. No URI or secret
// is stored outside the Keystore-protected link. A new pairing starts off.
const AUTO: &str = "auto-folder.v1";
pub fn automatic(dir: &Path) -> bool {
    paired(dir) && std::fs::read(dir.join(AUTO)).is_ok_and(|bytes| bytes == b"enabled")
}
pub fn allow_automatic(dir: &Path, on: bool) -> Result<()> {
    let path = dir.join(AUTO);
    if on {
        if !paired(dir) {
            return Err(LOCKED.into());
        }
        let temp = dir.join("auto-folder.new");
        std::fs::write(&temp, b"enabled")?;
        std::fs::rename(temp, &path)?;
    } else if path.try_exists()? {
        std::fs::remove_file(path)?;
    }
    Ok(())
}
fn string(env: &mut JNIEnv, value: JObject) -> Result<String> {
    if value.is_null() {
        return Err(ACCESS.into());
    }
    let s = JString::from(value);
    let result: String = env.get_string(&s)?.into();
    if result.is_empty() || result.len() > 8192 || result.chars().any(char::is_control) {
        return Err(ACCESS.into());
    }
    Ok(result)
}
fn selected(env: &mut JNIEnv, r: GlobalRef, link: &Link) -> Result<Document> {
    if !link.uri.starts_with("content://") {
        return Err(LOCKED.into());
    }
    let text = env.new_string(&link.uri)?;
    let uri = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&text)],
        )?
        .l()?;
    if uri.is_null()
        || !env
            .call_static_method(
                CONTRACT,
                "isTreeUri",
                "(Landroid/net/Uri;)Z",
                &[JValue::Object(&uri)],
            )?
            .z()?
    {
        return Err(LOCKED.into());
    }
    Ok(Document {
        uri: env.new_global_ref(uri)?,
        r,
        vm: Arc::new(env.get_java_vm()?),
    })
}
fn read_link(env: &mut JNIEnv, db: &Path) -> Result<Link> {
    let data = Sealed::read_folder(env, &saved(db)).map_err(|_| LOCKED)?;
    serde_json::from_str(&data).map_err(|_| LOCKED.into())
}
impl Document {
    fn scope(&self, env: &mut JNIEnv, take: bool) -> Result<()> {
        let op = if take {
            "takePersistableUriPermission"
        } else {
            "releasePersistableUriPermission"
        };
        env.call_method(
            self.r.as_obj(),
            op,
            "(Landroid/net/Uri;I)V",
            &[JValue::Object(self.uri.as_obj()), JValue::Int(3)],
        )?;
        Ok(())
    }
    fn as_text(&self, env: &mut JNIEnv) -> Result<String> {
        let text = env
            .call_method(self.uri.as_obj(), "toString", "()Ljava/lang/String;", &[])?
            .l()?;
        string(env, text)
    }
    fn resolve(&self, env: &mut JNIEnv, id: Option<&str>, listing: bool) -> Result<Document> {
        let tree = self.uri.as_obj();
        let id = if let Some(id) = id {
            JObject::from(env.new_string(id)?)
        } else {
            env.call_static_method(
                CONTRACT,
                "getTreeDocumentId",
                "(Landroid/net/Uri;)Ljava/lang/String;",
                &[JValue::Object(tree)],
            )?
            .l()?
        };
        let method = if listing {
            "buildChildDocumentsUriUsingTree"
        } else {
            "buildDocumentUriUsingTree"
        };
        let uri = env
            .call_static_method(
                CONTRACT,
                method,
                "(Landroid/net/Uri;Ljava/lang/String;)Landroid/net/Uri;",
                &[JValue::Object(tree), JValue::Object(&id)],
            )?
            .l()?;
        if uri.is_null() {
            return Err(ACCESS.into());
        }
        Ok(Document {
            uri: env.new_global_ref(uri)?,
            r: self.r.clone(),
            vm: self.vm.clone(),
        })
    }
    fn names(&self, env: &mut JNIEnv) -> Result<Listing> {
        let target = self.resolve(env, None, true)?;
        let projection = env.new_object_array(2, "java/lang/String", JObject::null())?;
        for (i, col) in ["document_id", "_display_name"].iter().enumerate() {
            let s = env.new_string(*col)?;
            env.set_object_array_element(&projection, i as i32, &s)?;
        }
        let null = JObject::null();
        let cursor=env.call_method(self.r.as_obj(),"query","(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Landroid/database/Cursor;",&[JValue::Object(target.uri.as_obj()),JValue::Object(&projection),JValue::Object(&null),JValue::Object(&null),JValue::Object(&null)])?.l()?;
        if cursor.is_null() {
            return Err(ACCESS.into());
        }
        let result = (|| -> Result<Listing> {
            let extras = env
                .call_method(&cursor, "getExtras", "()Landroid/os/Bundle;", &[])?
                .l()?;
            if !extras.is_null() {
                let k = env.new_string("loading")?;
                let err = env.new_string("error")?;
                if env
                    .call_method(
                        &extras,
                        "getBoolean",
                        "(Ljava/lang/String;)Z",
                        &[JValue::Object(&k)],
                    )?
                    .z()?
                    || env
                        .call_method(
                            &extras,
                            "containsKey",
                            "(Ljava/lang/String;)Z",
                            &[JValue::Object(&err)],
                        )?
                        .z()?
                {
                    return Err(PENDING.into());
                }
            }
            let idx = |env: &mut JNIEnv, name: &str| -> Result<i32> {
                let col = env.new_string(name)?;
                Ok(env
                    .call_method(
                        &cursor,
                        "getColumnIndexOrThrow",
                        "(Ljava/lang/String;)I",
                        &[JValue::Object(&col)],
                    )?
                    .i()?)
            };
            let (id, name) = (idx(env, "document_id")?, idx(env, "_display_name")?);
            let mut out = Listing::new();
            let mut count = 0;
            while env.call_method(&cursor, "moveToNext", "()Z", &[])?.z()? {
                count += 1;
                if count > MAX_DOCS {
                    return Err("Слишком много файлов. Выбери отдельную папку DayVector.".into());
                }
                env.with_local_frame(8, |env| -> Result<()> {
                    let value = env
                        .call_method(
                            &cursor,
                            "getString",
                            "(I)Ljava/lang/String;",
                            &[JValue::Int(name)],
                        )?
                        .l()?;
                    if value.is_null() {
                        return Ok(());
                    }
                    let name = string(env, value)?;
                    if FolderCatalog::is_name(&name) {
                        let value = env
                            .call_method(
                                &cursor,
                                "getString",
                                "(I)Ljava/lang/String;",
                                &[JValue::Int(id)],
                            )?
                            .l()?;
                        if out.insert(name, string(env, value)?).is_some() {
                            return Err(RACE.into());
                        }
                    }
                    Ok(())
                })?;
            }
            Ok(out)
        })();
        if result.is_err() {
            let _ = env.exception_clear();
        }
        env.call_method(cursor, "close", "()V", &[])?;
        result
    }
    fn put(&self, env: &mut JNIEnv, name: &str, data: &[u8]) -> Result<()> {
        let parent = self.resolve(env, None, false)?;
        let mime = env.new_string("application/octet-stream")?;
        let pending = format!("DV-{}.pending", uuid::Uuid::new_v4());
        let temp = env.new_string(&pending)?;
        let created=env.call_static_method(CONTRACT,"createDocument","(Landroid/content/ContentResolver;Landroid/net/Uri;Ljava/lang/String;Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(self.r.as_obj()),JValue::Object(parent.uri.as_obj()),JValue::Object(&mime),JValue::Object(&temp)])?.l()?;
        if created.is_null() {
            return Err(ACCESS.into());
        }
        let mut file = Document {
            uri: env.new_global_ref(created)?,
            r: self.r.clone(),
            vm: self.vm.clone(),
        };
        // Publish only after read-back, so another phone never treats a partial
        // snapshot as current. A provider without rename can use manual export.
        if file.name()? != pending {
            return Err(ACCESS.into());
        }
        file.write(data)?;
        if file.read()? != data {
            return Err(ACCESS.into());
        }
        let final_name = env.new_string(name)?;
        let uri=env.call_static_method(CONTRACT,"renameDocument","(Landroid/content/ContentResolver;Landroid/net/Uri;Ljava/lang/String;)Landroid/net/Uri;",
         &[JValue::Object(self.r.as_obj()),JValue::Object(file.uri.as_obj()),JValue::Object(&final_name)])?.l()?;
        if uri.is_null() {
            return Err(ACCESS.into());
        }
        file.uri = env.new_global_ref(uri)?;
        if file.name()? != name || file.read()? != data {
            return Err(ACCESS.into());
        }
        Ok(())
    }
}

fn prepare(
    root: Document,
    db: PathBuf,
    secret: Secret,
    link: Option<FolderMark>,
) -> Result<Output> {
    let (plan, title) = {
        let mut env = root.vm.attach_current_thread()?;
        let check = (|| -> Result<_> {
            let title = root.resolve(&mut env, None, false)?.name()?;
            let names = root.names(&mut env)?;
            let store = Store::open(&db)?;
            let catalog = store.folder_catalog(names.keys().map(String::as_str), link.as_ref())?;
            let plan = store.preview_folder(catalog, &secret, time::now(), |n| {
                let id = names.get(n).ok_or(RACE)?;
                root.resolve(&mut env, Some(id), false)?
                    .read()
                    .map_err(|_| PENDING.into())
            })?;
            Ok((plan, title))
        })();
        if check.is_err() && env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return Err(ACCESS.into());
        }
        check?
    };
    Ok(Output::Folder(Arc::new(Pending {
        root,
        db,
        secret,
        link,
        title,
        plan,
    })))
}
pub(super) fn connect(root: Document, db: PathBuf, secret: Secret) -> Result<Output> {
    if saved(&db).exists() {
        return Err(LOCKED.into());
    }
    prepare(root, db, secret, None)
}
pub fn use_link(env: &mut JNIEnv, a: &JObject, db: PathBuf, forget: bool) -> Result<Rc<Job>> {
    let vm = env.get_java_vm()?;
    let r = portable_file::resolver(env, a)?;
    let r = env.new_global_ref(r)?;
    Job::start(!forget, move || {
        let mut env = vm.attach_current_thread()?;
        let _guard = BUSY.lock().map_err(|_| LOCKED)?;
        let loaded = read_link(&mut env, &db);
        if forget {
            allow_automatic(db.parent().ok_or(LOCKED)?, false)?;
            let _ = env.exception_clear();
            let release = loaded
                .and_then(|l| selected(&mut env, r, &l))
                .and_then(|root| root.scope(&mut env, false));
            let _ = env.exception_clear();
            let file = saved(&db);
            if file.exists() {
                std::fs::remove_file(file)?;
            }
            return Ok(Output::Done(if release.is_ok(){
                "Папка отключена. Ключ подключения удалён с телефона. Файлы в хранилище остались."
            }else{
                "Ключ подключения удалён. Проверь доступ к папке в настройках Android. Файлы остались в хранилище."
            }.into()));
        }
        let mut link = loaded?;
        let root = selected(&mut env, r, &link)?;
        let pass = Zeroizing::new(std::mem::take(&mut link.password));
        let mark = link.mark.clone();
        drop(env);
        prepare(root, db, pass, Some(mark))
    })
}
impl Pending {
    pub fn apply(&self, take: &[bool]) -> Result<Output> {
        self.reconcile(take, false)
    }
    pub fn apply_automatic(&self) -> Result<Output> {
        self.reconcile(&[], true)
    }
    fn reconcile(&self, take: &[bool], auto: bool) -> Result<Output> {
        let _guard = BUSY.lock().map_err(|_| LOCKED)?;
        let mut env = self.root.vm.attach_current_thread()?;
        let uri = self.root.as_text(&mut env)?;
        let file = saved(&self.db);
        if let Some(mark) = &self.link {
            let current = read_link(&mut env, &self.db)?;
            if current.uri != uri || current.mark != *mark {
                return Err(LOCKED.into());
            }
        } else if file.exists() {
            return Err(LOCKED.into());
        }
        let names = self.root.names(&mut env)?;
        if !self
            .plan
            .catalog()
            .matches(names.keys().map(String::as_str))
        {
            return Err(RACE.into());
        }
        let mut store = Store::open(&self.db)?;
        let dir = self.db.parent().ok_or(LOCKED)?;
        if auto && (!automatic(dir) || self.link.is_none() || !self.plan.automatic_allowed()) {
            return Err(LOCKED.into());
        }
        if self.link.is_none() {
            allow_automatic(dir, false)?;
            self.root.scope(&mut env, true).map_err(|_| {
                "Провайдер не сохраняет доступ к папке. Используй обмен отдельными файлами."
            })?;
        }
        let result = (|| -> Result<Output> {
            let prepared = store.apply_folder(&self.plan, take, time::now())?;
            let sent = prepared.output.is_some();
            if let Some((name, data)) = prepared.output {
                self.root.put(&mut env, &name, &data).map_err(|_| PARTIAL)?;
            }
            let link = Link {
                uri,
                password: self.secret.to_string(),
                mark: prepared.mark,
            };
            let plain = Zeroizing::new(serde_json::to_vec(&link)?);
            Sealed::save_folder(&mut env, &file, &plain).map_err(|_| {
                "Данные сверены, но сохранить подключение не удалось. Подключи эту папку заново."
            })?;
            let r = self.plan.review().report();
            let received = r.added + r.updated + take.iter().filter(|x| **x).count();
            let state = if sent {
                "Новая версия записана и проверена. Для облака дождись окончания загрузки."
            } else {
                "Файл уже актуален."
            };
            let date = time::format(time::now()).unwrap_or_default();
            Ok(Output::Done(format!(
                "Папка «{}» · {date}\nПринято записей — {received}. {state}",
                self.title
            )))
        })();
        if result.is_err() {
            let _ = env.exception_clear();
            if self.link.is_none() {
                let _ = self.root.scope(&mut env, false);
                let _ = env.exception_clear();
            }
        }
        result
    }
}
