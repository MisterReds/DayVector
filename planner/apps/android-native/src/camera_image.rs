//! In-memory photo editor. Only a recompressed crop becomes a message attachment.
use super::{camera_ndk::Shot, Result};
use crate::{
    document::Document,
    photo::{Framing, Size},
};
use jni::{
    objects::{GlobalRef, JByteArray, JObject, JValue},
    JNIEnv,
};
use std::sync::mpsc::{self, Receiver};
pub struct Photo {
    pub start: Framing,
    full: GlobalRef,
    thumb: GlobalRef,
}
const BAD: &str = "Кадр не прочитан. Попробуй переснять.";
pub(super) type Pending<T> = Receiver<std::result::Result<T, &'static str>>;
fn worker<T: Send + 'static>(
    env: &JNIEnv,
    work: impl FnOnce(&mut JNIEnv) -> Result<T> + Send + 'static,
) -> Result<Pending<T>> {
    let vm = env.get_java_vm()?;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("dayvector-photo".into())
        .spawn(move || {
            let Ok(mut env) = vm.attach_current_thread() else {
                return;
            };
            let result = env.with_local_frame(40, |env| work(env)).map_err(|_| BAD);
            if result.is_err() {
                let _ = env.exception_clear();
            }
            let _ = tx.send(result);
        })?;
    Ok(rx)
}
fn dimensions(env: &mut JNIEnv, picture: &JObject) -> Result<Size> {
    let w = env.call_method(picture, "getWidth", "()I", &[])?.i()?;
    let h = env.call_method(picture, "getHeight", "()I", &[])?.i()?;
    if w < 1 || h < 1 || w.max(h) > 2560 || i64::from(w) * i64::from(h) > 4_000_000 {
        return Err(BAD.into());
    }
    Ok((w, h))
}
fn apply<'a>(env: &mut JNIEnv<'a>, pic: &GlobalRef, crop: Framing) -> Result<JObject<'a>> {
    let size = dimensions(env, pic.as_obj())?;
    let [x, y, w, h] = crop.rect(size);
    let matrix = env.new_object("android/graphics/Matrix", "()V", &[])?;
    env.call_method(
        &matrix,
        "setRotate",
        "(F)V",
        &[JValue::Float(crop.angle as f32)],
    )?;
    let bitmap = env
        .call_static_method(
            "android/graphics/Bitmap",
            "createBitmap",
            "(Landroid/graphics/Bitmap;IIIILandroid/graphics/Matrix;Z)Landroid/graphics/Bitmap;",
            &[
                JValue::Object(pic.as_obj()),
                JValue::Int(x),
                JValue::Int(y),
                JValue::Int(w),
                JValue::Int(h),
                JValue::Object(&matrix),
                JValue::Bool(1),
            ],
        )?
        .l()?;
    if bitmap.is_null() {
        return Err(BAD.into());
    }
    Ok(bitmap)
}

impl Photo {
    pub fn decode(env: &JNIEnv, shot: Shot) -> Result<Pending<Photo>> {
        worker(env, move |env| {
            let bytes = env.byte_array_from_slice(&shot.bytes)?;
            let opts = env.new_object("android/graphics/BitmapFactory$Options", "()V", &[])?;
            let decode = |env: &mut JNIEnv| -> Result<GlobalRef> {
                let value = env
                    .call_static_method(
                        "android/graphics/BitmapFactory",
                        "decodeByteArray",
                        "([BIILandroid/graphics/BitmapFactory$Options;)Landroid/graphics/Bitmap;",
                        &[
                            JValue::Object(&bytes),
                            JValue::Int(0),
                            JValue::Int(shot.bytes.len() as i32),
                            JValue::Object(&opts),
                        ],
                    )?
                    .l()?;
                Ok(env.new_global_ref(value)?)
            };
            env.set_field(&opts, "inJustDecodeBounds", "Z", JValue::Bool(1))?;
            decode(env)?;
            let w = env.get_field(&opts, "outWidth", "I")?.i()?;
            let h = env.get_field(&opts, "outHeight", "I")?.i()?;
            if w.min(h) < 240 || w.max(h) > 2560 || i64::from(w) * i64::from(h) > 4_000_000 {
                return Err(BAD.into());
            }
            env.set_field(&opts, "inJustDecodeBounds", "Z", JValue::Bool(0))?;
            let full = decode(env)?;
            if full.as_obj().is_null() {
                return Err(BAD.into());
            }
            let (w, h) = dimensions(env, full.as_obj())?;
            let len = w.max(h).min(800);
            let thumb = env
                .call_static_method(
                    "android/graphics/Bitmap",
                    "createScaledBitmap",
                    "(Landroid/graphics/Bitmap;IIZ)Landroid/graphics/Bitmap;",
                    &[
                        JValue::Object(full.as_obj()),
                        JValue::Int(w * len / w.max(h)),
                        JValue::Int(h * len / w.max(h)),
                        JValue::Bool(1),
                    ],
                )?
                .l()?;
            if thumb.is_null() {
                return Err(BAD.into());
            }
            Ok(Photo {
                full,
                thumb: env.new_global_ref(thumb)?,
                start: Framing {
                    angle: shot.angle,
                    edges: [0; 4],
                },
            })
        })
    }
    pub fn preview(&self, env: &mut JNIEnv, target: &JObject, crop: Framing) -> Result<()> {
        let pic = apply(env, &self.thumb, crop)?;
        env.call_method(
            target,
            "setImageBitmap",
            "(Landroid/graphics/Bitmap;)V",
            &[JValue::Object(&pic)],
        )?;
        Ok(())
    }
    pub fn encode(&self, env: &JNIEnv, crop: Framing) -> Result<Pending<Document>> {
        let full = self.full.clone();
        worker(env, move |env| {
            let bitmap = apply(env, &full, crop)?;
            let (w, h) = dimensions(env, &bitmap)?;
            let format = env
                .get_static_field(
                    "android/graphics/Bitmap$CompressFormat",
                    "JPEG",
                    "Landroid/graphics/Bitmap$CompressFormat;",
                )?
                .l()?;
            for quality in [90, 80, 68] {
                let data = env.new_object("java/io/ByteArrayOutputStream", "()V", &[])?;
                if !env
                    .call_method(
                        &bitmap,
                        "compress",
                        "(Landroid/graphics/Bitmap$CompressFormat;ILjava/io/OutputStream;)Z",
                        &[
                            JValue::Object(&format),
                            JValue::Int(quality),
                            JValue::Object(&data),
                        ],
                    )?
                    .z()?
                {
                    return Err(BAD.into());
                }
                let size = env.call_method(&data, "size", "()I", &[])?.i()? as usize;
                if size > crate::document::LIMIT {
                    continue;
                }
                let bytes =
                    JByteArray::from(env.call_method(&data, "toByteArray", "()[B", &[])?.l()?);
                let raw = env.convert_byte_array(&bytes)?;
                let mut doc = Document::single(
                    &format!("Снимок {w}×{h}.jpg"),
                    "image/jpeg",
                    raw,
                )?;
                doc.captured = true;
                return Ok(doc);
            }
            Err(BAD.into())
        })
    }
}
