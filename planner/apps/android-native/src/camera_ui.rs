//! The camera temporarily replaces the visible chat. Its draft and attachment
//! stay untouched until the user accepts the rendered JPEG.
use super::super::{
    camera_image::{Pending, Photo},
    camera_ndk::{self, Cmd, Event, Worker},
};
use super::*;
use crate::{
    document::Document,
    photo::{self, Framing, Size},
};
use std::{
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};
const CLOSED: &str = "Камера остановлена. Черновик сохранён в чате.";
const DENIED: &str =
    "Нет доступа к камере. Разреши съёмку или вернись в чат и выбери фото через «+».";
const BAD: &str = "Снимок не получен. Можно попробовать ещё раз.";
enum State {
    Waiting(Instant),
    Opening(Worker, Instant),
    Size(Worker, Size, i32, Instant),
    Surface(Worker, Size, Instant),
    Ready(Worker),
    Capturing(Worker, Instant),
    Decoding(Pending<Photo>),
    Review(Photo),
    Writing(Pending<Document>),
    Paused,
    Stopped,
    Settings,
}
pub(super) struct Screen {
    root: GlobalRef,
    stage: State,
    replacing: bool,
    rotation: i32,
    asks: usize,
    close: GlobalRef,
    action: GlobalRef,
    retake: GlobalRef,
    reset: GlobalRef,
    turn: GlobalRef,
    crop: GlobalRef,
    sliders: Vec<GlobalRef>,
    image: GlobalRef,
    frame: GlobalRef,
    body: GlobalRef,
    tools: GlobalRef,
    shape: Option<(bool, u8)>,
    surface: GlobalRef,
    framing: Framing,
    editing: bool,
}
fn rotation(env: &mut JNIEnv, a: &JObject) -> Result<i32> {
    let manager = env
        .call_method(a, "getWindowManager", "()Landroid/view/WindowManager;", &[])?
        .l()?;
    let display = env
        .call_method(
            manager,
            "getDefaultDisplay",
            "()Landroid/view/Display;",
            &[],
        )?
        .l()?;
    Ok(env.call_method(display, "getRotation", "()I", &[])?.i()? * 90)
}
fn granted(env: &mut JNIEnv, a: &JObject) -> Result<bool> {
    let name = env.new_string("android.permission.CAMERA")?;
    Ok(env
        .call_method(
            a,
            "checkSelfPermission",
            "(Ljava/lang/String;)I",
            &[JValue::Object(&name)],
        )?
        .i()?
        == 0)
}
fn clicked(env: &mut JNIEnv, b: &GlobalRef) -> Result<bool> {
    if !checked(env, b)? {
        return Ok(false);
    }
    set_bool(env, b.as_obj(), "setChecked", false)?;
    Ok(true)
}
fn settings(env: &mut JNIEnv, a: &JObject) -> Result<()> {
    let package = JString::from(
        env.call_method(a, "getPackageName", "()Ljava/lang/String;", &[])?
            .l()?,
    );
    let name: String = env.get_string(&package)?.into();
    let link = env.new_string(format!("package:{name}"))?;
    let uri = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&link)],
        )?
        .l()?;
    let key = env.new_string("android.settings.APPLICATION_DETAILS_SETTINGS")?;
    let intent = env.new_object(
        "android/content/Intent",
        "(Ljava/lang/String;Landroid/net/Uri;)V",
        &[JValue::Object(&key), JValue::Object(&uri)],
    )?;
    env.call_method(
        a,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&intent)],
    )?;
    Ok(())
}
impl Screen {
    pub(super) fn open(env: &mut JNIEnv, a: &JObject, replacing: bool) -> Result<Self> {
        let root = inflate(env, a, "camera")?;
        let mut get = |id| named_ref(env, a, &root, id);
        let mut s = Self {
            stage: State::Paused,
            replacing,
            rotation: 0,
            asks: 0,
            close: get("cam_close")?,
            action: get("cam_action")?,
            retake: get("cam_retake")?,
            reset: get("cam_reset")?,
            turn: get("cam_turn")?,
            crop: get("cam_crop")?,
            sliders: ["cam_left", "cam_top", "cam_right", "cam_bottom"]
                .into_iter()
                .map(&mut get)
                .collect::<Result<_>>()?,
            image: get("cam_image")?,
            frame: get("cam_frame")?,
            body: get("cam_body")?,
            tools: get("cam_tools")?,
            shape: None,
            surface: get("cam_surface")?,
            framing: Framing::default(),
            editing: false,
            root: env.new_global_ref(&root)?,
        };
        set_content(env, a, &root)?;
        if s.start(env, a).is_err() {
            let _ = env.exception_clear();
            s.error(env, a, BAD)?;
        }
        Ok(s)
    }
    fn start(&mut self, env: &mut JNIEnv, a: &JObject) -> Result<()> {
        self.editing = false;
        self.stage = State::Paused;
        self.rotation = rotation(env, a)?;
        let null = JObject::null();
        env.call_method(
            self.image.as_obj(),
            "setImageBitmap",
            "(Landroid/graphics/Bitmap;)V",
            &[JValue::Object(&null)],
        )?;
        if !granted(env, a)? {
            self.asks += 1;
            let name = env.new_string("android.permission.CAMERA")?;
            let list = env.new_object_array(1, "java/lang/String", &name)?;
            self.stage = State::Waiting(Instant::now());
            self.render(
                env,
                a,
                "Ожидаю разрешения на съёмку…",
                "Сделать снимок",
                false,
            )?;
            env.call_method(
                a,
                "requestPermissions",
                "([Ljava/lang/String;I)V",
                &[JValue::Object(&list), JValue::Int(84)],
            )?;
        } else {
            self.stage = State::Opening(
                camera_ndk::start(env.get_java_vm()?, self.rotation)?,
                Instant::now(),
            );
            self.render(env, a, "Открываю камеру…", "Сделать снимок", false)?;
        }
        Ok(())
    }
    fn render(
        &self,
        env: &mut JNIEnv,
        a: &JObject,
        msg: &str,
        primary: &str,
        enabled: bool,
    ) -> Result<()> {
        let root = self.root.as_obj();
        let review = matches!(self.stage, State::Review(_));
        let ready = matches!(self.stage, State::Ready(_));
        let looking = matches!(
            self.stage,
            State::Opening(..)
                | State::Size(..)
                | State::Surface(..)
                | State::Ready(_)
                | State::Capturing(..)
        );
        let busy = !enabled;
        visible(env, self.surface.as_obj(), looking)?;
        visible(
            env,
            self.image.as_obj(),
            review || matches!(self.stage, State::Writing(..)),
        )?;
        for (id, show) in [
            ("cam_controls", review),
            ("cam_edges", review && self.editing),
            ("cam_reset", review),
            ("cam_retake", review),
            ("cam_wait", busy && !ready),
        ] {
            let v = view(env, a, root, id)?;
            visible(env, &v, show)?;
        }
        dawn::field(
            env,
            a,
            root,
            "cam_title",
            if review {
                "Проверь фото"
            } else {
                "Камера"
            },
        )?;
        dawn::field(env, a, root, "cam_status", msg)?;
        button_text(env, self.action.as_obj(), primary)?;
        button_text(
            env,
            self.crop.as_obj(),
            if self.editing {
                "Готово"
            } else {
                "Обрезать"
            },
        )?;
        set_bool(env, self.action.as_obj(), "setEnabled", enabled)
    }
    fn error(&mut self, env: &mut JNIEnv, a: &JObject, msg: &str) -> Result<()> {
        self.stage = State::Stopped;
        self.render(env, a, msg, "Попробовать снова", true)
    }
    fn denied(&mut self, env: &mut JNIEnv, a: &JObject) -> Result<()> {
        if self.asks >= 2 {
            self.stage = State::Settings;
            self.render(env, a, DENIED, "Настройки доступа", true)
        } else {
            self.stage = State::Stopped;
            self.render(env, a, DENIED, "Разрешить съёмку", true)
        }
    }
    fn holder<'a>(&self, env: &mut JNIEnv<'a>) -> Result<JObject<'a>> {
        Ok(env
            .call_method(
                self.surface.as_obj(),
                "getHolder",
                "()Landroid/view/SurfaceHolder;",
                &[],
            )?
            .l()?)
    }
    fn size(&self, env: &mut JNIEnv, size: Size, angle: i32) -> Result<bool> {
        let w = env
            .call_method(self.frame.as_obj(), "getWidth", "()I", &[])?
            .i()?;
        let h = env
            .call_method(self.frame.as_obj(), "getHeight", "()I", &[])?
            .i()?;
        if w <= 0 || h <= 0 {
            return Ok(false);
        }
        let (x, y) = photo::fit(size, (w, h), angle);
        let params = env
            .call_method(
                self.surface.as_obj(),
                "getLayoutParams",
                "()Landroid/view/ViewGroup$LayoutParams;",
                &[],
            )?
            .l()?;
        env.set_field(&params, "width", "I", JValue::Int(x))?;
        env.set_field(&params, "height", "I", JValue::Int(y))?;
        env.call_method(
            self.surface.as_obj(),
            "setLayoutParams",
            "(Landroid/view/ViewGroup$LayoutParams;)V",
            &[JValue::Object(&params)],
        )?;
        let holder = self.holder(env)?;
        env.call_method(
            holder,
            "setFixedSize",
            "(II)V",
            &[JValue::Int(size.0), JValue::Int(size.1)],
        )?;
        Ok(true)
    }
    fn window(&self, env: &mut JNIEnv, wanted: Size) -> Result<Option<GlobalRef>> {
        let holder = self.holder(env)?;
        let surface = env
            .call_method(&holder, "getSurface", "()Landroid/view/Surface;", &[])?
            .l()?;
        if surface.is_null() || !env.call_method(&surface, "isValid", "()Z", &[])?.z()? {
            return Ok(None);
        }
        let r = env
            .call_method(&holder, "getSurfaceFrame", "()Landroid/graphics/Rect;", &[])?
            .l()?;
        let w = env.call_method(&r, "width", "()I", &[])?.i()?;
        let h = env.call_method(&r, "height", "()I", &[])?.i()?;
        if (w, h) != wanted {
            return Ok(None);
        }
        Ok(Some(env.new_global_ref(surface)?))
    }
    fn review(&self, env: &mut JNIEnv, a: &JObject) -> Result<()> {
        self.render(
            env,
            a,
            if self.editing {
                "Подвинь края снимка."
            } else if self.replacing {
                "Это фото заменит текущее вложение."
            } else {
                "Фото останется в черновике до отправки."
            },
            if self.replacing {
                "Заменить файл"
            } else {
                "Прикрепить"
            },
            true,
        )
    }
    fn apply(&self, env: &mut JNIEnv, photo: &Photo) -> Result<()> {
        for (s, value) in self.sliders.iter().zip(self.framing.edges) {
            int(env, s.as_obj(), "setProgress", value)?;
        }
        photo.preview(env, self.image.as_obj(), self.framing)
    }
    // The active camera has more space than the crop controls. Rotate just
    // the layout when the display changes, keeping an unsent photo in memory.
    fn arrange(&mut self, env: &mut JNIEnv) -> Result<bool> {
        let body = self.body.as_obj();
        let w = env.call_method(body, "getWidth", "()I", &[])?.i()?;
        let h = env.call_method(body, "getHeight", "()I", &[])?.i()?;
        if w <= 0 || h <= 0 {
            return Ok(false);
        }
        let horizontal = w > h;
        let share = if horizontal {
            43
        } else if self.editing {
            54
        } else if matches!(self.stage, State::Review(_)) {
            37
        } else {
            27
        };
        if self.shape == Some((horizontal, share)) {
            return Ok(false);
        }
        int(env, body, "setOrientation", i32::from(!horizontal))?;
        for (target, percent) in [(&self.frame, 100 - share), (&self.tools, share)] {
            let (width, height) = if horizontal { (0, -1) } else { (-1, 0) };
            let lp = env.new_object(
                "android/widget/LinearLayout$LayoutParams",
                "(IIF)V",
                &[
                    JValue::Int(width),
                    JValue::Int(height),
                    JValue::Float(percent as f32),
                ],
            )?;
            env.call_method(
                target.as_obj(),
                "setLayoutParams",
                "(Landroid/view/ViewGroup$LayoutParams;)V",
                &[JValue::Object(&lp)],
            )?;
        }
        self.shape = Some((horizontal, share));
        Ok(true)
    }
    fn tick(&mut self, env: &mut JNIEnv, a: &JObject) -> Result<Exit> {
        if clicked(env, &self.close)? {
            return Ok(Exit::Cancel);
        }
        if self.arrange(env)? {
            return Ok(Exit::Stay);
        }
        let action = clicked(env, &self.action)?;
        let stale = |at: &Instant| at.elapsed() > Duration::from_secs(12);
        if matches!(
            self.stage,
            State::Ready(_) | State::Opening(..) | State::Size(..) | State::Surface(..)
        ) && rotation(env, a)? != self.rotation
        {
            self.start(env, a)?;
            return Ok(Exit::Stay);
        }
        match &self.stage {
            State::Paused => self.error(env, a, CLOSED)?,
            State::Stopped if action => self.start(env, a)?,
            State::Settings if action => {
                self.stage = State::Waiting(Instant::now());
                settings(env, a)?;
            }
            State::Settings | State::Stopped => {}
            State::Waiting(at) => {
                if granted(env, a)? {
                    self.start(env, a)?;
                } else if at.elapsed() > Duration::from_millis(750) {
                    self.denied(env, a)?;
                }
            }
            State::Size(_, size, angle, at) => {
                let size = *size;
                if stale(at) {
                    return Err(BAD.into());
                }
                if self.size(env, size, *angle)? {
                    if let State::Size(w, _, _, at) =
                        std::mem::replace(&mut self.stage, State::Paused)
                    {
                        self.stage = State::Surface(w, size, at);
                    }
                }
            }
            State::Surface(w, size, at) => {
                if stale(at) {
                    return Err(BAD.into());
                }
                if let Some(surface) = self.window(env, *size)? {
                    w.commands.send(Cmd::Surface(surface)).map_err(|_| BAD)?;
                    if let State::Surface(w, _, at) =
                        std::mem::replace(&mut self.stage, State::Paused)
                    {
                        self.stage = State::Opening(w, at);
                    }
                }
            }
            State::Ready(w) if action => {
                w.commands.send(Cmd::Capture).map_err(|_| BAD)?;
                if let State::Ready(w) = std::mem::replace(&mut self.stage, State::Paused) {
                    self.stage = State::Capturing(w, Instant::now());
                    self.render(env, a, "Обрабатываю снимок…", "Снимаю…", false)?;
                }
            }
            State::Opening(_, at) | State::Capturing(_, at) if stale(at) => {
                self.error(env, a, BAD)?
            }
            State::Opening(w, _) | State::Ready(w) | State::Capturing(w, _) => match w
                .events
                .try_recv()
            {
                Ok(Event::Size(config, angle)) => {
                    if let State::Opening(w, at) = std::mem::replace(&mut self.stage, State::Paused)
                    {
                        self.stage = State::Size(w, config.preview, angle, at);
                    }
                }
                Ok(Event::Live) => {
                    if let State::Opening(w, _) = std::mem::replace(&mut self.stage, State::Paused)
                    {
                        self.stage = State::Ready(w);
                        self.render(env, a, "Помести документ в рамку.", "Сделать снимок", true)?;
                    }
                }
                Ok(Event::Photo(shot)) => {
                    self.stage = State::Decoding(Photo::decode(env, shot)?);
                    self.render(env, a, "Обрабатываю снимок…", "Подготовка…", false)?;
                }
                Ok(Event::Failure(msg)) => self.error(env, a, msg)?,
                Err(TryRecvError::Disconnected) => self.error(env, a, BAD)?,
                Err(TryRecvError::Empty) => (),
            },
            State::Decoding(rx) => match rx.try_recv() {
                Ok(Ok(p)) => {
                    self.framing = p.start;
                    self.apply(env, &p)?;
                    self.stage = State::Review(p);
                    self.review(env, a)?;
                }
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => self.error(env, a, BAD)?,
                Err(TryRecvError::Empty) => (),
            },
            State::Review(photo) => {
                if clicked(env, &self.retake)? {
                    self.start(env, a)?;
                    return Ok(Exit::Stay);
                }
                let mut current = self.framing;
                if self.editing {
                    for (i, s) in self.sliders.iter().enumerate() {
                        current.edges[i] = env
                            .call_method(s.as_obj(), "getProgress", "()I", &[])?
                            .i()?;
                    }
                }
                if clicked(env, &self.turn)? {
                    current = current.turned();
                }
                if clicked(env, &self.reset)? {
                    current = photo.start;
                }
                if current != self.framing {
                    self.framing = current;
                    self.apply(env, photo)?;
                }
                if clicked(env, &self.crop)? {
                    self.editing = !self.editing;
                    self.review(env, a)?;
                }
                if action {
                    self.stage = State::Writing(photo.encode(env, self.framing)?);
                    self.render(env, a, "Готовлю фото без метаданных…", "Подготовка…", false)?;
                }
            }
            State::Writing(rx) => match rx.try_recv() {
                Ok(Ok(doc)) => return Ok(Exit::Attach(doc)),
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => self.error(env, a, BAD)?,
                Err(TryRecvError::Empty) => (),
            },
        }
        Ok(Exit::Stay)
    }
}
enum Exit {
    Stay,
    Cancel,
    Attach(Document),
}
impl Ui {
    pub(in crate::android) fn stop_camera(&mut self) {
        if let Some(c) = &mut self.camera {
            if matches!(
                c.stage,
                State::Opening(..)
                    | State::Ready(..)
                    | State::Size(..)
                    | State::Surface(..)
                    | State::Capturing(..)
            ) {
                c.stage = State::Paused;
            }
        }
    }
    pub(super) fn poll_camera(
        &mut self,
        env: &mut JNIEnv,
        a: &JObject,
        store: &Store,
    ) -> Result<()> {
        let Some(c) = &mut self.camera else {
            return Ok(());
        };
        match c.tick(env, a) {
            Ok(Exit::Stay) => Ok(()),
            Ok(outcome) => {
                if let Exit::Attach(doc) = outcome {
                    self.accept_photo(doc);
                }
                self.show(env, a, store, Page::Chat)
            }
            Err(_) => {
                let _ = env.exception_clear();
                c.error(env, a, BAD)
            }
        }
    }
}
