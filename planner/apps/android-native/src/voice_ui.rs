use super::*;
use crate::dictation::{self, Model as Engine, Transcript};
use crate::giga_install as giga;
use crate::voice::{self, RATE};
use jni::JavaVM;
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const MIC: &str = "Микрофон недоступен. Проверьте доступ в настройках Android.";
const CANCEL: &str = "Запись отменена.";
static ACCESS_VOICE: Mutex<()> = Mutex::new(());

#[derive(Default, Clone)]
pub(super) struct Voice {
    pub(super) dir: PathBuf,
    pub(super) giga_dir: PathBuf,
    partial: String,
    processed: u64,
    confirm: Option<Instant>,
    job: Option<Rc<Worker>>,
    title: String,
    decoding: Option<Instant>,
}
struct Worker {
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    finish: Arc<AtomicBool>,
    recording: bool,
    engine: Engine,
    started: Instant,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
enum Event {
    Progress(String),
    Decoding(Instant),
    Partial(u64, String),
    Done(R<Option<Transcript>>),
}

impl Ui {
    pub(crate) fn stop_voice(&self) {
        if let Some(job) = &self.chat.voice.job {
            if job.recording && self.chat.voice.decoding.is_none() {
                job.finish.store(true, Ordering::Release);
            }
        }
    }
}

fn launch_chatgpt(env: &mut JNIEnv, a: &JObject) -> Result<()> {
    let pm = env
        .call_method(
            a,
            "getPackageManager",
            "()Landroid/content/pm/PackageManager;",
            &[],
        )?
        .l()?;
    let name = env.new_string("com.openai.chatgpt")?;
    let intent = env
        .call_method(
            pm,
            "getLaunchIntentForPackage",
            "(Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&name)],
        )?
        .l()?;
    if intent.is_null() {
        return Err("ChatGPT unavailable".into());
    }
    env.call_method(
        a,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&intent)],
    )?;
    Ok(())
}

fn permitted(env: &mut JNIEnv, a: &JObject) -> Result<bool> {
    let name = env.new_string("android.permission.RECORD_AUDIO")?;
    if env
        .call_method(
            a,
            "checkSelfPermission",
            "(Ljava/lang/String;)I",
            &[JValue::Object(&name)],
        )?
        .i()?
        == 0
    {
        return Ok(true);
    }
    let list = env.new_object_array(1, "java/lang/String", &name)?;
    env.call_method(
        a,
        "requestPermissions",
        "([Ljava/lang/String;I)V",
        &[JValue::Object(&list), JValue::Int(83)],
    )?;
    Ok(false)
}

impl Voice {
    pub(super) fn open(&self) -> bool {
        self.job.is_some()
    }
    pub(super) fn selected(&self) -> Option<Engine> {
        Engine::load(
            self.dir.parent()?,
            giga::installed(&self.giga_dir),
            voice::installed(&self.dir),
        )
    }
    fn choose(&self, model: Engine) -> String {
        if self.dir.parent().is_some_and(|dir| model.save(dir).is_ok()) {
            format!("{} · микрофон готов", model.name())
        } else {
            "Не удалось сохранить выбор модели.".into()
        }
    }
    pub(super) fn render(
        &self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
        settings: bool,
    ) -> Result<()> {
        let settings = settings && !self.open();
        for (id, show) in [
            ("voice_settings", settings),
            ("chat_forget_voice", settings && self.dir.is_dir()),
            ("chat_forget_giga", settings && self.giga_dir.is_dir()),
            ("voice_box", self.open()),
        ] {
            let item = view(env, a, root, id)?;
            visible(env, &item, show)?;
        }
        if settings {
            let chosen = self.selected();
            for (id, model, ready, size) in [
                (
                    "voice_giga",
                    Engine::Giga,
                    giga::installed(&self.giga_dir),
                    "183 МБ",
                ),
                (
                    "voice_whisper",
                    Engine::Whisper,
                    voice::installed(&self.dir),
                    "26 МБ",
                ),
            ] {
                let button = view(env, a, root, id)?;
                let name = model.name();
                let label = if !ready {
                    format!("Скачать {name} · {size}")
                } else if chosen == Some(model) {
                    format!("✓  {name} · выбрано")
                } else {
                    format!("Выбрать {name}")
                };
                button_text(env, &button, &label)?;
            }
        }
        let recording = self.job.as_ref().is_some_and(|j| j.recording) && self.decoding.is_none();
        set_bool(env, root, "setKeepScreenOn", recording)?;
        let Some(job) = &self.job else { return Ok(()) };
        let done = view(env, a, root, "voice_done")?;
        visible(env, &done, recording)?;
        button_text(env, &done, "В текст")?;
        dawn::field(env, a, root, "voice_title", &self.title)?;
        self.details(env, a, root, job)
    }
    fn details(&self, env: &mut JNIEnv, a: &JObject, root: &JObject, job: &Worker) -> Result<()> {
        let preview = view(env, a, root, "voice_partial")?;
        visible(env, &preview, !self.partial.is_empty())?;
        set_text(env, &preview, &self.partial)?;
        let info = if self.confirm.is_some() {
            "Нажми «Отмена» ещё раз, чтобы удалить всю запись.".into()
        } else if !job.recording {
            "После загрузки модель будет выбрана".into()
        } else if self.processed > 0 {
            format!(
                "{} · обработано до {}",
                job.engine.name(),
                dictation::clock(self.processed)
            )
        } else if self.decoding.is_some() {
            "Текст появится в черновике".into()
        } else {
            format!("Идёт запись · {}", job.engine.name())
        };
        dawn::field(env, a, root, "voice_info", &info)
    }

    pub(super) fn command(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        c: Command,
        status: &mut String,
    ) -> Result<()> {
        use Command::*;
        match c {
            VoiceCancel | Back => {
                if self
                    .job
                    .as_ref()
                    .is_some_and(|j| j.recording && j.started.elapsed() >= Duration::from_secs(30))
                    && !self
                        .confirm
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
                {
                    self.confirm = Some(Instant::now());
                    return Ok(());
                }
                self.job = None;
                self.partial.clear();
                status.clear();
            }
            External if !self.open() => {
                *status = if launch_chatgpt(env, a).is_ok() {
                    "Вставьте расшифровку из ChatGPT в поле сообщения."
                } else {
                    let _ = env.exception_clear();
                    "Не удалось открыть ChatGPT. Проверьте, установлено ли приложение."
                }
                .into();
            }
            VoiceDone => {
                self.confirm = None;
                if let Some(job) = &self.job {
                    job.finish.store(true, Ordering::Release)
                }
            }
            ForgetVoice | ForgetGiga if !self.open() => {
                *status = if let Ok(_guard) = ACCESS_VOICE.try_lock() {
                    if std::fs::remove_dir_all(if c == ForgetGiga {
                        &self.giga_dir
                    } else {
                        &self.dir
                    })
                    .is_ok()
                    {
                        "Модель удалена с телефона."
                    } else {
                        "Не удалось удалить модель."
                    }
                } else {
                    "Операция ещё завершается. Повторите чуть позже."
                }
                .into();
            }
            Mic if !self.open() => {
                dawn::hide_keyboard(env, a)?;
                status.clear();
                if let Some(model) = self.selected() {
                    match permitted(env, a) {
                        Ok(true) => self.start(Some(env.get_java_vm()?), status, model),
                        Ok(false) => *status = "Разреши доступ и нажми на микрофон ещё раз.".into(),
                        Err(_) => {
                            let _ = env.exception_clear();
                            *status = MIC.into();
                        }
                    }
                }
            }
            Giga | Whisper if !self.open() => {
                let (model, ready) = if c == Giga {
                    (Engine::Giga, giga::installed(&self.giga_dir))
                } else {
                    (Engine::Whisper, voice::installed(&self.dir))
                };
                status.clear();
                if ready {
                    *status = self.choose(model);
                } else {
                    self.start(None, status, model);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn start(&mut self, vm: Option<JavaVM>, status: &mut String, engine: Engine) {
        let large = engine == Engine::Giga;
        self.confirm = None;
        self.partial.clear();
        self.processed = 0;
        let recording = vm.is_some();
        let (tx, events) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let finish = Arc::new(AtomicBool::new(false));
        let job = Worker {
            events,
            recording,
            engine,
            started: Instant::now(),
            cancel: cancel.clone(),
            finish: finish.clone(),
        };
        let dir = if large {
            self.giga_dir.clone()
        } else {
            self.dir.clone()
        };
        let name = if large { "GigaAM" } else { "Whisper Tiny" };
        self.decoding = None;
        self.title = if recording {
            "Включаю микрофон…"
        } else {
            "Начинаю загрузку…"
        }
        .into();
        let run = move || {
            let cancelled = || cancel.load(Ordering::Acquire);
            let work = || -> R<Option<Transcript>> {
                let _guard = ACCESS_VOICE
                    .try_lock()
                    .map_err(|_| "Предыдущая операция завершается. Попробуйте ещё раз.")?;
                if cancelled() {
                    return Err(CANCEL);
                }
                if let Some(vm) = vm {
                    dictation::run(
                        &dir,
                        engine,
                        cancelled,
                        |sink| {
                            let result = record(&vm, &tx, &cancel, &finish, sink);
                            let _ = tx.send(Event::Decoding(Instant::now()));
                            result
                        },
                        |seconds, text| {
                            let mut tail = text.chars().rev().take(110).collect::<Vec<_>>();
                            tail.reverse();
                            let _ = tx.send(Event::Partial(seconds, tail.into_iter().collect()));
                        },
                    )
                    .map(Some)
                } else {
                    let percent = std::cell::Cell::new(0);
                    let progress = |n| {
                        if percent.replace(n) != n {
                            let _ = tx.send(Event::Progress(format!("{name} · {n}%")));
                        }
                        !cancelled()
                    };
                    if large {
                        giga::download(&dir, progress)?;
                    } else {
                        voice::download(&dir, progress)?;
                    }
                    Ok(None)
                }
            };
            let _ = tx.send(Event::Done(work()));
        };
        if thread::Builder::new()
            .name("dictation".into())
            .stack_size(6 * 1024 * 1024)
            .spawn(run)
            .is_ok()
        {
            self.job = Some(Rc::new(job));
        } else {
            *status = "Не удалось запустить голосовой ввод.".into()
        }
    }

    pub(super) fn poll(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
        status: &mut String,
        text: &mut String,
    ) -> Result<bool> {
        let Some(job) = &self.job else {
            return Ok(false);
        };
        let mut progress = false;
        let mut redraw = false;
        if self
            .confirm
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(5))
        {
            self.confirm = None;
            redraw = true;
        }
        loop {
            let event = if job.cancel.load(Ordering::Acquire) {
                Event::Done(Err(CANCEL))
            } else {
                match job.events.try_recv() {
                    Ok(event) => event,
                    Err(TryRecvError::Disconnected) => Event::Done(Err("Голосовой ввод прерван.")),
                    Err(TryRecvError::Empty) => break,
                }
            };
            match event {
                Event::Partial(t, tail) => {
                    self.partial = tail;
                    self.processed = t;
                    self.details(env, a, root, job)?;
                }
                Event::Progress(label) => {
                    self.title = label;
                    progress = true;
                }
                Event::Decoding(start) => {
                    self.decoding = Some(start);
                    self.title = "Распознаю на телефоне…".into();
                    redraw = true;
                }
                Event::Done(result) => {
                    let engine = job.engine;
                    self.job = None;
                    self.partial.clear();
                    *status = match result {
                        Ok(Some(words)) => {
                            if !text.is_empty() && !text.ends_with(char::is_whitespace) {
                                text.push(' ')
                            }
                            text.push_str(&words.text);
                            let elapsed = self
                                .decoding
                                .take()
                                .map(|t| t.elapsed().as_secs_f32())
                                .unwrap_or_default();
                            if let Some(warning) = words.warning {
                                format!("Сохранена часть записи. {warning}")
                            } else if text.len() > 48000 {
                                "Длинный текст будет отправлен как TXT. Проверь его.".into()
                            } else {
                                format!("Готово за {:.1} с · Проверьте текст", elapsed)
                                    .replace('.', ",")
                            }
                        }
                        Ok(None) => self.choose(engine),
                        Err(msg) => msg.into(),
                    };
                    return Ok(true);
                }
            }
        }
        if let Some(start) = self.decoding {
            let elapsed = start.elapsed().as_secs();
            if elapsed > 0 {
                let label = format!("Распознаю · {}", dictation::clock(elapsed));
                if self.title != label {
                    self.title = label;
                    progress = true;
                }
            }
        }
        if progress && !redraw {
            dawn::field(env, a, root, "voice_title", &self.title)?
        }
        Ok(redraw)
    }
}

// Direct calls to framework AudioRecord. Nonblocking reads let pause/cancel
// release the microphone even on a stalled audio route.
fn record(
    vm: &JavaVM,
    tx: &mpsc::Sender<Event>,
    cancel: &AtomicBool,
    finish: &AtomicBool,
    sink: &mut dictation::Sink,
) -> R<()> {
    let mut env = vm.attach_current_thread().map_err(|_| MIC)?;
    let env = &mut *env;
    let mut capture = || -> jni::errors::Result<_> {
        const CLASS: &str = "android/media/AudioRecord";
        let args = [JValue::Int(RATE as i32), JValue::Int(16), JValue::Int(2)]; // mono, PCM 16 bit
        let min = env
            .call_static_method(CLASS, "getMinBufferSize", "(III)I", &args)?
            .i()?;
        if min <= 0 {
            return Err(jni::errors::Error::NullPtr("unsupported microphone"));
        }
        let mic = env.new_object(
            CLASS,
            "(IIIII)V",
            &[
                JValue::Int(1),
                args[0],
                args[1],
                args[2],
                JValue::Int(min.max(12800)),
            ],
        )?;
        let result = read_pcm(env, &mic, tx, cancel, finish, sink);
        if env.exception_check()? {
            env.exception_clear()?;
        }
        let _ = env.call_method(&mic, "stop", "()V", &[]);
        if env.exception_check()? {
            env.exception_clear()?;
        }
        env.call_method(&mic, "release", "()V", &[])?;
        result
    };
    let result = capture();
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result.map_err(|_| MIC)?
}

fn read_pcm(
    env: &mut JNIEnv,
    mic: &JObject,
    tx: &mpsc::Sender<Event>,
    cancel: &AtomicBool,
    finish: &AtomicBool,
    sink: &mut dictation::Sink,
) -> jni::errors::Result<R<()>> {
    let mut pcm = Zeroizing::new([0i16; 1600]);
    let buf = env.new_short_array(1600)?;
    if cancel.load(Ordering::Acquire) {
        return Ok(Err(CANCEL));
    }
    env.call_method(mic, "startRecording", "()V", &[])?;
    if env.call_method(mic, "getRecordingState", "()I", &[])?.i()? != 3 {
        return Ok(Err(MIC));
    }
    let start = Instant::now();
    let mut last = start;
    let mut wave = String::new();
    let mut peak = 0;
    let mut data_at = start;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(Err(CANCEL));
        }
        if finish.load(Ordering::Acquire) {
            break;
        }
        let n = env
            .call_method(
                mic,
                "read",
                "([SIII)I",
                &[
                    JValue::Object(&buf),
                    JValue::Int(0),
                    JValue::Int(1600),
                    JValue::Int(1),
                ],
            )?
            .i()?;
        if n < 0 || data_at.elapsed() > Duration::from_secs(3) {
            return Ok(Err(MIC));
        }
        if n == 0 {
            thread::sleep(Duration::from_millis(15));
            continue;
        }
        data_at = Instant::now();
        let input = &mut pcm[..n as usize];
        env.get_short_array_region(&buf, 0, input)?;
        if let Err(e) = sink.push(input) {
            return Ok(Err(e));
        }
        for s in input {
            peak = peak.max(s.unsigned_abs())
        }
        if last.elapsed() >= Duration::from_millis(125) {
            if wave.chars().count() >= 11 {
                wave.remove(0);
            }
            let level = peak.max(1).ilog2().saturating_sub(7).min(7) as usize;
            wave.push(['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][level]);
            let wave = wave
                .chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            let _ = tx.send(Event::Progress(format!(
                "{}    {wave}",
                dictation::clock(start.elapsed().as_secs())
            )));
            last = Instant::now();
            peak = 0;
        }
    }
    Ok(Ok(()))
}
