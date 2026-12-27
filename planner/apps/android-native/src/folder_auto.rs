//! Foreground, opt-in exchange. Never borrow the editor or the UI connection
//! from a worker. Drop an obsolete read and review again on a safe screen.
use super::super::vault_file::{folder, Job, Output};
use super::*;
use planner_local_store::reminders::exchange_revision;
use std::time::{Duration, Instant};

const EDIT_DELAY: Duration = Duration::from_secs(4);
const REOPEN_DELAY: Duration = Duration::from_secs(25);
#[derive(Clone, Default)]
pub(super) struct Auto {
    pub(super) enabled: bool,
    job: Option<Rc<Job>>,
    writing: bool,
    notice: bool,
    incoming: bool,
    status: String,
    seen: u64,
    due: Option<Instant>,
    last: Option<Instant>,
    checked: Option<i64>,
    changed: bool,
}
impl Auto {
    fn phase(&self) -> Phase {
        if !self.enabled {
            Phase::Off
        } else if self.notice {
            Phase::Held
        } else if self.writing {
            Phase::Writing
        } else if self.job.is_some() {
            Phase::Reading
        } else if self.changed || self.seen != exchange_revision() {
            Phase::Waiting
        } else if let Some(time) = self.checked {
            Phase::Done(time)
        } else {
            Phase::Starting
        }
    }
    pub(super) fn status(&self) -> &str {
        if self.writing {
            "Записываю изменения…"
        } else if self.job.is_some() {
            "Проверяю общую папку…"
        } else if self.status.is_empty() {
            "Сверю при открытии плана и после правок."
        } else {
            &self.status
        }
    }
    pub(super) fn writing(&self) -> bool {
        self.writing
    }
    pub(super) fn toggle(&mut self, dir: &std::path::Path, on: bool) -> String {
        if self.writing || folder::allow_automatic(dir, on).is_err() {
            return "Настройка не изменилась. Проверь подключение к папке.".into();
        }
        *self = Self::default();
        if on {
            self.resume(true);
            "Автосверка включена на этом телефоне.".into()
        } else {
            "Автосверка выключена. Папка остаётся подключённой.".into()
        }
    }
    fn resume(&mut self, on: bool) {
        if !on {
            *self = Self::default();
            return;
        }
        self.enabled = true;
        if !self.notice && self.due.is_none() {
            // The previous read may have finished several hours ago while the
            // activity was paused. Do not apply that preview on return.
            if !self.writing {
                self.job = None;
            }
            if self.seen != 0 && self.seen != exchange_revision() {
                self.changed = true;
            }
            self.seen = exchange_revision();
            let soon = Instant::now() + Duration::from_secs(1);
            self.due = Some(if self.changed {
                soon
            } else {
                self.last.map_or(soon, |t| soon.max(t + REOPEN_DELAY))
            });
        }
    }
    pub(super) fn manual(&mut self, enabled: bool) {
        *self = Self {
            enabled,
            seen: exchange_revision(),
            last: Some(Instant::now()),
            checked: Some(time::now()),
            ..Default::default()
        };
    }
    pub(super) fn defer_read(&mut self) {
        if self.enabled && !self.writing && self.job.take().is_some() {
            self.due = Some(Instant::now() + EDIT_DELAY);
        }
    }
    fn stop(&mut self, reason: &str) {
        self.status = format!("{reason}\nАвтосверка приостановлена. Нажми «Сверить изменения».");
        self.writing = false;
        self.notice = true;
        self.job = None;
        self.due = None;
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Off,
    Held,
    Waiting,
    Starting,
    Reading,
    Writing,
    Done(i64),
}
pub(super) struct Badge {
    phase: Phase,
    hint: GlobalRef,
    notice: GlobalRef,
}
impl Ui {
    pub(super) fn build_folder_badge(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
    ) -> Result<()> {
        let notice = named_ref(env, a, root, "day_exchange")?;
        self.clicks.push(Click {
            button: notice.clone(),
            action: Action::Push(Page::Vault),
        });
        self.folder_badge = Some(Badge {
            phase: Phase::Off,
            notice,
            hint: named_ref(env, a, root, "folder_hint")?,
        });
        self.folder_hint(env)
    }
    pub(super) fn folder_hint(&mut self, env: &mut JNIEnv) -> Result<()> {
        let Some(badge) = self.folder_badge.as_mut() else {
            return Ok(());
        };
        let phase = self.exchange.phase();
        if badge.phase == phase {
            return Ok(());
        }
        let stamp;
        let title = match phase {
            Phase::Off | Phase::Held => "",
            Phase::Waiting => "Сохранено на телефоне · ожидает сверки",
            Phase::Starting => "Ожидание сверки с папкой…",
            Phase::Reading => "Проверяю общую папку…",
            Phase::Writing => "Сверяю изменения в папке…",
            Phase::Done(at) => {
                stamp = format!("Папка сверена · {}", time::clock(at)?);
                &stamp
            }
        };
        visible(env, badge.notice.as_obj(), phase == Phase::Held)?;
        if !title.is_empty() {
            set_text(env, badge.hint.as_obj(), title)?;
        }
        visible(env, badge.hint.as_obj(), !title.is_empty())?;
        badge.phase = phase;
        Ok(())
    }
    pub(in crate::android) fn resume_exchange(&mut self) {
        self.exchange.resume(folder::automatic(&self.private_dir));
    }
    fn exchange_safe(&self, env: &mut JNIEnv) -> bool {
        matches!(
            self.page,
            Page::Today | Page::Day(_) | Page::Week(_) | Page::Month(_) | Page::Inbox
        ) && self.card.is_none()
            && self.quick_root.is_none()
            && self.picker.is_none()
            && self.sync_job.is_none()
            && self
                .grid
                .as_ref()
                .is_none_or(|grid| !grid.showing(env).unwrap_or(true))
    }
    pub(super) fn poll_exchange(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
    ) -> Result<()> {
        if !self.exchange.enabled || self.exchange.notice {
            return Ok(());
        }
        let now = Instant::now();
        let rev = exchange_revision();
        if self.exchange.seen != rev {
            self.exchange.seen = rev;
            self.exchange.changed = true;
            self.exchange.due = Some(now + EDIT_DELAY);
        }
        let mut redraw = false;
        if let Some(result) = self.exchange.job.as_ref().and_then(|j| j.poll()) {
            self.exchange.job = None;
            match result {
                Ok(Output::Folder(p)) => {
                    if self.exchange.due.is_some() || !self.exchange_safe(env) {
                        // Local changes or a newly opened form invalidate this preview.
                        self.exchange.due.get_or_insert(now + EDIT_DELAY);
                    } else if !p.plan.automatic_allowed() {
                        let r = p.plan.review().report();
                        let reason = match (r.conflicts.len(), r.changes_visibility) {
                            (0, _) => "Проверь изменения в корзине или архиве.".to_owned(),
                            (n, true) => {
                                format!("Разных версий — {n}. Проверь также корзину и архив.")
                            }
                            (n, false) => {
                                format!("Записей с разными правками на двух устройствах — {n}.")
                            }
                        };
                        self.exchange.stop(&reason);
                    } else {
                        let r = p.plan.review().report();
                        self.exchange.incoming = r.added + r.updated > 0;
                        match Job::start(false, move || p.apply_automatic()) {
                            Ok(job) => {
                                self.exchange.writing = true;
                                self.exchange.job = Some(job);
                            }
                            Err(_) => self.exchange.stop("Не удалось начать запись."),
                        }
                    }
                }
                Ok(Output::Done(message)) => {
                    redraw = self.exchange.incoming;
                    self.exchange.writing = false;
                    self.exchange.status = message;
                    self.exchange.checked = Some(time::now());
                    self.exchange.changed = self.exchange.due.is_some();
                }
                Err(message) => {
                    redraw = self.exchange.writing;
                    self.exchange.stop(&message);
                }
                _ => self.exchange.stop("Не удалось завершить обмен."),
            }
            if (self.page == Page::Vault && self.vault.idle_home())
                || ((redraw || self.exchange.notice) && self.exchange_safe(env))
            {
                let pos = self.position(env)?;
                self.show_at(env, a, store, self.page.clone(), pos)?;
            }
        } else if self.exchange.job.is_none()
            && self.exchange.due.is_some_and(|at| now >= at)
            && self.exchange_safe(env)
        {
            self.exchange.due = None;
            self.exchange.last = Some(now);
            let path = self.private_dir.join("planner.sqlite3");
            match folder::use_link(env, a, path, false) {
                Ok(job) => self.exchange.job = Some(job),
                Err(_) => {
                    let _ = env.exception_clear();
                    self.exchange.stop("Не удалось проверить папку.");
                    let pos = self.position(env)?;
                    self.show_at(env, a, store, self.page.clone(), pos)?;
                }
            }
        }
        Ok(())
    }
}
