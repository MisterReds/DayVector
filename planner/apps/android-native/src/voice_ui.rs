use super::*;
use crate::giga_install as giga;
use crate::voice::{self, LIMIT, RATE};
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
    setup: bool,
    job: Option<Rc<Worker>>,
    title: String,
    decoding: Option<Instant>,
}
struct Worker {
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    finish: Arc<AtomicBool>,
    recording: bool,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
enum Event {
    Progress(String),
    Decoding(Instant),
    Done(R<Option<String>>),
}

impl Ui {
    pub(crate) fn stop_voice(&self) {
        if let Some(job) = &self.chat.voice.job {
            if job.recording && self.chat.voice.decoding.is_none() {
                job.cancel.store(true, Ordering::Release);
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
        self.setup || self.job.is_some()
    }
    pub(super) fn render(
        &self,
        env: &mut JNIEnv,
        a: &JObject,
        root: &JObject,
        settings: bool,
    ) -> Result<()> {
        let forget = view(env, a, root, "chat_forget_voice")?;
        visible(env, &forget, settings && self.dir.is_dir())?;
        let forget = view(env, a, root, "chat_forget_giga")?;
        visible(env, &forget, settings && self.giga_dir.is_dir())?;
        let strip = view(env, a, root, "voice_box")?;
        visible(env, &strip, self.open())?;
        if !self.open() {
            return Ok(());
        }
        let recording = self.job.as_ref().is_some_and(|j| j.recording) && self.decoding.is_none();
        let done = view(env, a, root, "voice_done")?;
        visible(env, &done, recording)?;
        button_text(env, &done, "В текст")?;
        for id in ["voice_giga", "voice_external", "voice_whisper"] {
            let button = view(env, a, root, id)?;
            visible(env, &button, self.setup)?;
            if self.setup && id == "voice_giga" {
                button_text(
                    env,
                    &button,
                    if giga::installed(&self.giga_dir) {
                        "Записать · GigaAM"
                    } else {
                        "Скачать GigaAM · 183 МБ"
                    },
                )?;
            }
            if self.setup && id == "voice_whisper" {
                button_text(
                    env,
                    &button,
                    if voice::installed(&self.dir) {
                        "Записать · Whisper Tiny"
                    } else {
                        "Скачать Whisper Tiny · 26 МБ"
                    },
                )?;
            }
        }
        dawn::field(env, a, root, "voice_title", &self.title)?;
        dawn::field(
            env,
            a,
            root,
            "voice_info",
            if self.setup {
                "GigaAM лучше понимает русскую речь. Whisper Tiny занимает меньше места. Обе модели работают на телефоне после загрузки с Hugging Face. Из ChatGPT текст нужно скопировать."
            } else if recording {
                "Идёт запись · до 30 секунд"
            } else if self.decoding.is_some() {
                "Текст появится в поле сообщения"
            } else {
                "После загрузки выберите «Записать»"
            },
        )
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
                self.job = None;
                self.setup = false;
                status.clear();
            }
            External if self.setup => {
                self.setup = false;
                *status = if launch_chatgpt(env, a).is_ok() {
                    "Вставьте расшифровку из ChatGPT в поле сообщения."
                } else {
                    let _ = env.exception_clear();
                    "Не удалось открыть ChatGPT. Проверьте, установлено ли приложение."
                }
                .into();
            }
            VoiceDone => {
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
                self.setup = true;
                self.title = "Голосовой ввод".into();
            }
            Giga | Whisper if self.setup => {
                status.clear();
                let large = c == Giga;
                let ready = if large {
                    giga::installed(&self.giga_dir)
                } else {
                    voice::installed(&self.dir)
                };
                if !ready {
                    self.setup = false;
                    self.start(None, status, large);
                } else {
                    match permitted(env, a) {
                        Ok(true) => {
                            self.setup = false;
                            self.start(Some(env.get_java_vm()?), status, large);
                        }
                        Ok(false) => {
                            *status = "После разрешения нажмите «Записать». Изменить доступ можно в настройках Android.".into()
                        }
                        Err(_) => {
                            let _ = env.exception_clear();
                            *status = MIC.into();
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn start(&mut self, vm: Option<JavaVM>, status: &mut String, large: bool) {
        let recording = vm.is_some();
        let (tx, events) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let finish = Arc::new(AtomicBool::new(false));
        let job = Worker {
            events,
            recording,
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
            let work = || -> R<Option<String>> {
                let _guard = ACCESS_VOICE
                    .try_lock()
                    .map_err(|_| "Предыдущая операция завершается. Попробуйте ещё раз.")?;
                if cancelled() {
                    return Err(CANCEL);
                }
                if let Some(vm) = vm {
                    // Hash the pinned file once while recording. Join before
                    // inference, reusing the same checked file descriptor.
                    thread::scope(|scope| {
                        let verify = if large {
                            thread::Builder::new()
                                .name("verify-dictation".into())
                                .spawn_scoped(scope, || giga::prepare(&dir, cancelled))
                                .ok()
                        } else {
                            None
                        };
                        let samples = record(&vm, &tx, &cancel, &finish)?;
                        if cancelled() {
                            return Err(CANCEL);
                        }
                        let _ = tx.send(Event::Decoding(Instant::now()));
                        if large {
                            let file = match verify {
                                Some(handle) => handle
                                    .join()
                                    .map_err(|_| "Не удалось проверить GigaAM.")??,
                                None => giga::prepare(&dir, cancelled)?,
                            };
                            giga::transcribe(file, &samples, cancelled).map(Some)
                        } else {
                            voice::transcribe(&dir, &samples, cancelled).map(Some)
                        }
                    })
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
                    self.job = None;
                    *status = match result {
                        Ok(Some(words)) => {
                            if !text.is_empty() && !text.ends_with(char::is_whitespace) {
                                text.push(' ')
                            }
                            text.push_str(&words);
                            let elapsed = self
                                .decoding
                                .take()
                                .map(|t| t.elapsed().as_secs_f32())
                                .unwrap_or_default();
                            format!("Готово за {:.1} с · Проверьте текст", elapsed)
                                .replace('.', ",")
                        }
                        Ok(None) => "Модель готова. Нажмите микрофон и выберите «Записать».".into(),
                        Err(msg) => msg.into(),
                    };
                    return Ok(true);
                }
            }
        }
        if let Some(start) = self.decoding {
            let elapsed = start.elapsed().as_secs();
            if elapsed > 0 {
                let label = format!("Распознаю · {}:{:02}", elapsed / 60, elapsed % 60);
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
) -> R<Zeroizing<Vec<i16>>> {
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
        let result = read_pcm(env, &mic, tx, cancel, finish);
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
) -> jni::errors::Result<R<Zeroizing<Vec<i16>>>> {
    let mut pcm = Zeroizing::new(Vec::with_capacity(LIMIT));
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
    while pcm.len() < LIMIT && start.elapsed() < Duration::from_secs(30) {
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
        let offset = pcm.len();
        pcm.resize((offset + n as usize).min(LIMIT), 0);
        env.get_short_array_region(&buf, 0, &mut pcm[offset..])?;
        for s in &pcm[offset..] {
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
                "0:{:02} / 0:30    {wave}",
                start.elapsed().as_secs()
            )));
            last = Instant::now();
            peak = 0;
        }
    }
    Ok(Ok(pcm))
}
