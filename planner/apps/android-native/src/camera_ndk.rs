//! The device, its two outputs and every native camera pointer are confined
//! to one short-lived worker. No bitmap, microphone, file or app pointer is
//! exposed to Camera2 callbacks.
use crate::photo::{self, Streams};
use jni::{objects::GlobalRef, JavaVM};
use ndk_sys::*;
use std::{
    ffi::{c_void, CStr, CString},
    mem::MaybeUninit,
    ptr::null_mut,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[link(name = "camera2ndk")]
#[link(name = "mediandk")]
extern "C" {}
type R<T> = Result<T, &'static str>;
const NO_CAMERA: &str = "Совместимая камера недоступна. Можно выбрать готовое фото через «+».";
const OPEN: &str =
    "Не удалось открыть камеру. Проверь разрешение и закрой другие приложения с камерой.";
const CAPTURE: &str = "Снимок не получен. Попробуй ещё раз.";
const STOP: &str = "Камера закрыта.";
const DISPLAY: &str = "Видоискатель недоступен. Открой камеру заново.";
pub(super) struct Shot {
    pub bytes: Zeroizing<Vec<u8>>,
    pub angle: i32,
}
pub(super) enum Event {
    Size(Streams, i32),
    Live,
    Photo(Shot),
    Failure(&'static str),
}
pub(super) enum Cmd {
    Surface(GlobalRef),
    Capture,
}
pub(super) struct Worker {
    pub events: Receiver<Event>,
    pub commands: Sender<Cmd>,
}
pub(super) fn start(vm: JavaVM, display: i32) -> super::Result<Worker> {
    let (tx, events) = mpsc::channel();
    let (commands, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("dayvector-camera".into())
        .spawn(move || {
            if let Err(msg) = run(vm, display, &rx, &tx) {
                let _ = tx.send(Event::Failure(msg));
            }
        })?;
    Ok(Worker { events, commands })
}
fn status(code: camera_status_t, msg: &'static str) -> R<()> {
    if code.0 == 0 {
        Ok(())
    } else {
        Err(msg)
    }
}
struct Camera {
    manager: *mut ACameraManager,
    device: *mut ACameraDevice,
    window: *mut ANativeWindow,
    live: Output,
    shot: Output,
    reader: *mut AImageReader,
    outputs: *mut ACaptureSessionOutputContainer,
    session: *mut ACameraCaptureSession,
}
impl Drop for Camera {
    fn drop(&mut self) {
        // close() synchronously drains pending requests. Never invalidate the
        // reader or the Surface until the device has relinquished both.
        unsafe {
            if !self.session.is_null() {
                ACameraCaptureSession_close(self.session);
            }
            if !self.device.is_null() {
                ACameraDevice_close(self.device);
            }
            if !self.outputs.is_null() {
                ACaptureSessionOutputContainer_free(self.outputs);
            }
            self.live.close();
            self.shot.close();
            if !self.reader.is_null() {
                AImageReader_delete(self.reader);
            }
            if !self.window.is_null() {
                ANativeWindow_release(self.window);
            }
            if !self.manager.is_null() {
                ACameraManager_delete(self.manager);
            }
        }
    }
}

#[derive(Default)]
struct Output {
    request: *mut ACaptureRequest,
    target: *mut ACameraOutputTarget,
    output: *mut ACaptureSessionOutput,
}
impl Output {
    unsafe fn close(&mut self) {
        if !self.request.is_null() {
            ACaptureRequest_free(self.request);
        }
        if !self.target.is_null() {
            ACameraOutputTarget_free(self.target);
        }
        if !self.output.is_null() {
            ACaptureSessionOutput_free(self.output);
        }
    }
    unsafe fn init(
        &mut self,
        device: *mut ACameraDevice,
        all: *mut ACaptureSessionOutputContainer,
        window: *mut ANativeWindow,
        template: ACameraDevice_request_template,
    ) -> R<()> {
        if window.is_null() {
            return Err(DISPLAY);
        }
        status(ACaptureSessionOutput_create(window, &mut self.output), OPEN)?;
        status(ACaptureSessionOutputContainer_add(all, self.output), OPEN)?;
        status(ACameraOutputTarget_create(window, &mut self.target), OPEN)?;
        status(
            ACameraDevice_createCaptureRequest(device, template, &mut self.request),
            OPEN,
        )?;
        status(ACaptureRequest_addTarget(self.request, self.target), OPEN)
    }
}

struct Choice {
    id: CString,
    streams: Streams,
    angle: i32,
    back: bool,
}
struct Metadata(*mut ACameraMetadata);
impl Drop for Metadata {
    fn drop(&mut self) {
        unsafe { ACameraMetadata_free(self.0) }
    }
}
impl Metadata {
    fn field(&self, tag: acamera_metadata_tag, kind: u8) -> Option<ACameraMetadata_const_entry> {
        let mut out = MaybeUninit::uninit();
        unsafe {
            status(
                ACameraMetadata_getConstEntry(self.0, tag.0, out.as_mut_ptr()),
                NO_CAMERA,
            )
            .ok()?;
            let entry = out.assume_init();
            (entry.type_ == kind && entry.count > 0 && entry.count <= 16384).then_some(entry)
        }
    }
    fn config(&self, id: &CStr, display: i32) -> Option<Choice> {
        type T = acamera_metadata_tag;
        let lens = self.field(T::ACAMERA_LENS_FACING, 0)?;
        let orientation = self.field(T::ACAMERA_SENSOR_ORIENTATION, 1)?;
        let streams = self.field(T::ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS, 1)?;
        let (facing, sensor, sizes) = unsafe {
            let lens = *lens.data.u8_.as_ref()?;
            let orientation = *orientation.data.i32_.as_ref()?;
            if streams.data.i32_.is_null() {
                return None;
            }
            let sizes = std::slice::from_raw_parts(streams.data.i32_, streams.count as usize);
            (lens, orientation, photo::streams(sizes)?)
        };
        if !matches!(sensor, 0 | 90 | 180 | 270) {
            return None;
        }
        Some(Choice {
            id: id.to_owned(),
            angle: photo::angle(sensor, display, facing == 0),
            streams: sizes,
            back: facing == 1,
        })
    }
}
// A generation is an opaque integer, never dereferenced. Delayed driver
// callbacks cannot touch a released Rust object or cancel a new session.
static NEXT: AtomicUsize = AtomicUsize::new(1);
static FAILED: AtomicUsize = AtomicUsize::new(0);
unsafe extern "C" fn disconnected(id: *mut c_void, _: *mut ACameraDevice) {
    FAILED.fetch_max(id as usize, Ordering::Release);
}
unsafe extern "C" fn fault(id: *mut c_void, _: *mut ACameraDevice, _: i32) {
    FAILED.fetch_max(id as usize, Ordering::Release);
}
unsafe extern "C" fn closed(id: *mut c_void, _: *mut ACameraCaptureSession) {
    FAILED.fetch_max(id as usize, Ordering::Release);
}
unsafe extern "C" fn ready(_: *mut c_void, _: *mut ACameraCaptureSession) {}
impl Camera {
    fn create() -> R<Self> {
        let manager = unsafe { ACameraManager_create() };
        if manager.is_null() {
            return Err(NO_CAMERA);
        }
        Ok(Self {
            manager,
            device: null_mut(),
            window: null_mut(),
            live: Output::default(),
            shot: Output::default(),
            reader: null_mut(),
            outputs: null_mut(),
            session: null_mut(),
        })
    }
    fn choose(&self, display: i32) -> R<Choice> {
        let mut list = null_mut();
        let mut selected = None;
        unsafe {
            status(
                ACameraManager_getCameraIdList(self.manager, &mut list),
                NO_CAMERA,
            )?;
            let ids = list.as_ref().ok_or(NO_CAMERA)?;
            if !ids.cameraIds.is_null() {
                for i in 0..ids.numCameras.clamp(0, 128) as usize {
                    let id = *ids.cameraIds.add(i);
                    if id.is_null() {
                        continue;
                    }
                    let mut meta = null_mut();
                    if ACameraManager_getCameraCharacteristics(self.manager, id, &mut meta).0 != 0
                        || meta.is_null()
                    {
                        continue;
                    }
                    let m = Metadata(meta);
                    if let Some(c) = m.config(CStr::from_ptr(id), display) {
                        if c.back {
                            selected = Some(c);
                            break;
                        }
                        if selected.is_none() {
                            selected = Some(c);
                        }
                    }
                }
            }
            ACameraManager_deleteCameraIdList(list);
        }
        selected.ok_or(NO_CAMERA)
    }
    fn open(
        &mut self,
        env: &jni::JNIEnv,
        surface: &GlobalRef,
        config: &Choice,
        token: usize,
    ) -> R<()> {
        let context = token as *mut c_void;
        let mut device = ACameraDevice_StateCallbacks {
            context,
            onDisconnected: Some(disconnected),
            onError: Some(fault),
        };
        let state = ACameraCaptureSession_stateCallbacks {
            context,
            onClosed: Some(closed),
            onReady: Some(ready),
            onActive: Some(ready),
        };
        unsafe {
            self.window =
                ANativeWindow_fromSurface(env.get_native_interface(), surface.as_obj().as_raw());
            if self.window.is_null() {
                return Err(DISPLAY);
            }
            status(
                ACameraManager_openCamera(
                    self.manager,
                    config.id.as_ptr(),
                    &mut device,
                    &mut self.device,
                ),
                OPEN,
            )?;
            let (w, h) = config.streams.photo;
            if AImageReader_new(w, h, 256, 2, &mut self.reader).0 != 0 {
                return Err(OPEN);
            }
            let mut window = null_mut();
            if AImageReader_getWindow(self.reader, &mut window).0 != 0 {
                return Err(OPEN);
            }
            status(
                ACaptureSessionOutputContainer_create(&mut self.outputs),
                OPEN,
            )?;
            self.live.init(
                self.device,
                self.outputs,
                self.window,
                ACameraDevice_request_template::TEMPLATE_PREVIEW,
            )?;
            self.shot.init(
                self.device,
                self.outputs,
                window,
                ACameraDevice_request_template::TEMPLATE_STILL_CAPTURE,
            )?;
            // Rotate explicitly after decode. Never write location tags.
            let zero = 0i32;
            status(
                ACaptureRequest_setEntry_i32(
                    self.shot.request,
                    acamera_metadata_tag::ACAMERA_JPEG_ORIENTATION.0,
                    1,
                    &zero,
                ),
                CAPTURE,
            )?;
            status(
                ACameraDevice_createCaptureSession(
                    self.device,
                    self.outputs,
                    &state,
                    &mut self.session,
                ),
                OPEN,
            )?;
            let mut seq = 0;
            status(
                ACameraCaptureSession_setRepeatingRequest(
                    self.session,
                    null_mut(),
                    1,
                    &mut self.live.request,
                    &mut seq,
                ),
                OPEN,
            )
        }
    }
    fn shoot(&mut self) -> R<()> {
        let mut seq = 0;
        status(
            unsafe {
                ACameraCaptureSession_capture(
                    self.session,
                    null_mut(),
                    1,
                    &mut self.shot.request,
                    &mut seq,
                )
            },
            CAPTURE,
        )
    }
    fn read(&self) -> R<Option<Zeroizing<Vec<u8>>>> {
        let mut image = null_mut();
        unsafe {
            let code = AImageReader_acquireNextImage(self.reader, &mut image);
            if code == media_status_t::AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE {
                return Ok(None);
            }
            if code.0 != 0 || image.is_null() {
                return Err(CAPTURE);
            }
            let mut bytes = null_mut();
            let mut len = 0;
            let result = if AImage_getPlaneData(image, 0, &mut bytes, &mut len).0 == 0
                && !bytes.is_null()
                && (10..=12 * 1024 * 1024).contains(&len)
            {
                let b = std::slice::from_raw_parts(bytes, len as usize);
                if b.starts_with(&[255, 216, 255]) {
                    Ok(Some(Zeroizing::new(b.to_vec())))
                } else {
                    Err(CAPTURE)
                }
            } else {
                Err(CAPTURE)
            };
            AImage_delete(image);
            result
        }
    }
}
fn run(vm: JavaVM, display: i32, rx: &Receiver<Cmd>, tx: &Sender<Event>) -> R<()> {
    let env = vm.attach_current_thread().map_err(|_| OPEN)?;
    let mut cam = Camera::create()?;
    let config = cam.choose(display)?;
    tx.send(Event::Size(config.streams, config.angle))
        .map_err(|_| STOP)?;
    let Ok(Cmd::Surface(surface)) = rx.recv_timeout(Duration::from_secs(10)) else {
        return Err(DISPLAY);
    };
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    cam.open(&env, &surface, &config, token)?;
    tx.send(Event::Live).map_err(|_| STOP)?;
    loop {
        if FAILED.load(Ordering::Acquire) >= token {
            return Err(OPEN);
        }
        match rx.recv_timeout(Duration::from_millis(220)) {
            Ok(Cmd::Capture) => break,
            Ok(Cmd::Surface(_)) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    cam.shoot()?;
    let start = Instant::now();
    loop {
        if let Some(bytes) = cam.read()? {
            drop(cam);
            let _ = tx.send(Event::Photo(Shot {
                bytes,
                angle: config.angle,
            }));
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(8) || FAILED.load(Ordering::Acquire) >= token {
            return Err(CAPTURE);
        }
        if !matches!(
            rx.recv_timeout(Duration::from_millis(25)),
            Err(RecvTimeoutError::Timeout)
        ) {
            return Ok(());
        }
    }
}
