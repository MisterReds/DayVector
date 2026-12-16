use super::{sync_credentials::Sealed, Result};
use dayvector_sync_client::{HttpsTrust, LegacySubtaskConflict, SyncApi, SyncHalt};
use jni::JNIEnv;
use planner_local_store::{Store, SyncSummary};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

static RUNNING: AtomicBool = AtomicBool::new(false);
struct SingleJob;
impl Drop for SingleJob {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

pub struct Job(Receiver<Result<SyncSummary>>);
impl Job {
    pub fn start(env: &JNIEnv<'_>, path: PathBuf) -> Result<Self> {
        let vm = env.get_java_vm()?;
        let (send, receive) = mpsc::sync_channel(1);
        RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "Обмен уже идёт в другом окне.")?;
        let guard = SingleJob;
        std::thread::Builder::new()
            .name("dayvector-sync".into())
            .spawn(move || {
                let _guard=guard;
                let result = (|| -> Result<SyncSummary> {
                    let cfg = Sealed::read(&path.join("sync-connection.json"))?
                        .ok_or("Сохрани подключение.")?;
                    let trust = if cfg.ca.is_empty() {
                        HttpsTrust::WebPki
                    } else {
                        HttpsTrust::CustomCaOnly(cfg.ca.as_bytes())
                    };
                    let api = SyncApi::https(&cfg.origin, trust, || {
                        let mut env = vm.attach_current_thread()?;
                        cfg.decrypt(&mut env)
                    })
                    .map_err(|_| "Не удалось открыть защищённое подключение.")?;
                    let db = path.join("planner.sqlite3");
                    match Store::sync_configured(&db, &api) {
                        Ok(summary) => Ok(summary),
                        Err(err) => {
                            if let Some(halt) = err.downcast_ref::<SyncHalt>().copied() {
                                let store = Store::open(&db)?;
                                store.record_sync_halt(halt)?;
                                return Err(store.sync_recovery_state()?.map_or("Очередь сохранена.", |s| s.hint()).into());
                            }
                            if err.is::<LegacySubtaskConflict>() {
                                return Err(err);
                            }
                            Err("Обмен завершился не полностью. Очередь и правки сохранены; проверь подключение и повтори.".into())
                        }
                    }
                })();
                let _ = send.send(result);
            })?;
        Ok(Self(receive))
    }

    pub fn poll(&self) -> Option<String> {
        match self.0.try_recv() {
            Ok(Ok(s)) => {
                let root = format!("Задачи: отправлено {}, получено {}, в очереди {}. Конфликты: {}. Пропущенные карточки: {}.",
                    s.acknowledged, s.received, s.pending, s.conflicts, s.skipped);
                let children = if s.subtask_supported {
                    format!(" Подзадачи: отправлено {}, получено {}, локально ожидают {}.", s.subtask_sent, s.subtask_received, s.subtask_pending)
                } else if s.subtask_pending > 0 && !s.more {
                    format!(" Сервер не поддерживает обмен подзадачами, локально ожидают {}.", s.subtask_pending)
                } else {
                    String::new()
                };
                let warning = if s.subtask_conflicts > 0 {
                    " Конфликт версий подзадачи. Открой карточку для выбора версии. Остальные подзадачи продолжают обмен."
                } else if s.subtask_supported && !s.subtask_updates && s.subtask_pending > 0 && !s.more {
                    " Сервер не принимает обновления подзадач. Правки остаются в очереди."
                } else { "" };
                let local = if s.subtask_local > 0 {
                    format!(" Только на устройстве: {}. Проверь и пересохрани подзадачи. Для отправки нужна полная версия.", s.subtask_local)
                } else { String::new() };
                Some(format!("{root}{children}{warning}{local}{}", if s.more { " Остались данные для следующего обмена." } else { "" }))
            }
            Ok(Err(err))=>Some(err.to_string()),
            Err(TryRecvError::Disconnected)=>Some("Обмен прерван, очередь сохранена.".into()),
            Err(TryRecvError::Empty)=>None,
        }
    }
}
