//! Extract a few bounded JPEGs in the document worker. Keep only the
//! recompressed pictures and approximate seek times, never the container.
use super::{camera_image, Result};
use crate::{
    clip,
    document::{Document, LIMIT},
};
use jni::{
    objects::{JObject, JString, JValue},
    JNIEnv,
};
use std::{
    fs::File,
    os::fd::AsRawFd,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

fn metadata(env: &mut JNIEnv, decoder: &JObject, key: i32) -> Result<Option<u64>> {
    let j = JString::from(
        env.call_method(
            decoder,
            "extractMetadata",
            "(I)Ljava/lang/String;",
            &[JValue::Int(key)],
        )?
        .l()?,
    );
    if j.is_null() {
        return Ok(None);
    }
    let raw: String = env.get_string(&j)?.into();
    Ok(Some(raw.parse()?))
}

fn read(
    env: &mut JNIEnv,
    decoder: &JObject,
    pfd: &JObject,
    stop: &AtomicBool,
    until: Instant,
) -> Result<Document> {
    let fd = env
        .call_method(pfd, "getFileDescriptor", "()Ljava/io/FileDescriptor;", &[])?
        .l()?;
    env.call_method(
        decoder,
        "setDataSource",
        "(Ljava/io/FileDescriptor;)V",
        &[JValue::Object(&fd)],
    )?;
    let duration = metadata(env, decoder, 9)?.ok_or("duration")?;
    let w = metadata(env, decoder, 18)?.ok_or("width")?;
    let h = metadata(env, decoder, 19)?.ok_or("height")?;
    let rotation = metadata(env, decoder, 24)?.unwrap_or(0);
    let (width, height) = clip::shape(w, h, rotation).ok_or("dimensions")?;
    let mut frames = Vec::new();
    for ms in clip::times(duration).ok_or("duration")? {
        if stop.load(Ordering::Acquire) || Instant::now() >= until {
            return Err("cancelled".into());
        }
        let frame = env.with_local_frame(32, |env| -> Result<Option<Vec<u8>>> {
            let bitmap = env
                .call_method(
                    decoder,
                    "getScaledFrameAtTime",
                    "(JIII)Landroid/graphics/Bitmap;",
                    &[
                        JValue::Long((ms * 1000) as i64),
                        JValue::Int(3), // OPTION_CLOSEST
                        JValue::Int(width),
                        JValue::Int(height),
                    ],
                )?
                .l()?;
            if bitmap.is_null() {
                return Ok(None);
            }
            let bytes = camera_image::jpeg(env, &bitmap, LIMIT / 4)?;
            env.call_method(&bitmap, "recycle", "()V", &[])?;
            Ok(Some(bytes))
        })?;
        if let Some(bytes) = frame {
            frames.push((ms, bytes));
        }
    }
    Ok(Document::video(duration, frames)?)
}

pub(super) fn extract(
    env: &mut JNIEnv,
    file: &File,
    stop: &AtomicBool,
    until: Instant,
) -> std::result::Result<Document, String> {
    let result = (|| -> Result<Document> {
        let decoder = env.new_object("android/media/MediaMetadataRetriever", "()V", &[])?;
        // fromFd duplicates the fd, so the Rust File remains the sole owner of the original.
        let movie = (|| -> Result<Document> {
            let pfd = env
                .call_static_method(
                    "android/os/ParcelFileDescriptor",
                    "fromFd",
                    "(I)Landroid/os/ParcelFileDescriptor;",
                    &[JValue::Int(file.as_raw_fd())],
                )?
                .l()?;
            let decoded = read(env, &decoder, &pfd, stop, until);
            if decoded.is_err() {
                let _ = env.exception_clear();
            }
            env.call_method(pfd, "close", "()V", &[])?;
            decoded
        })();
        if movie.is_err() {
            let _ = env.exception_clear();
        }
        env.call_method(decoder, "release", "()V", &[])?;
        movie
    })();
    result.map_err(|_| {
        let _ = env.exception_clear();
        "На устройстве не удалось извлечь кадры. Попробуй MP4 или прикрепи снимок экрана.".into()
    })
}

pub(super) fn preview(env: &mut JNIEnv, target: &JObject, bytes: &[u8]) -> Result<()> {
    let encoded = env.byte_array_from_slice(bytes)?;
    let bitmap = env
        .call_static_method(
            "android/graphics/BitmapFactory",
            "decodeByteArray",
            "([BII)Landroid/graphics/Bitmap;",
            &[
                JValue::Object(&encoded),
                JValue::Int(0),
                JValue::Int(bytes.len() as i32),
            ],
        )?
        .l()?;
    if bitmap.is_null() {
        return Err("Не удалось показать кадр.".into());
    }
    env.call_method(
        target,
        "setImageBitmap",
        "(Landroid/graphics/Bitmap;)V",
        &[JValue::Object(&bitmap)],
    )?;
    Ok(())
}
