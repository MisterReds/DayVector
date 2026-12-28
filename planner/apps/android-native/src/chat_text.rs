//! Android system spans only. Keep native selection and the accessibility tree.
use super::*;
use crate::markup::{self, Style};
pub(super) fn answer(env: &mut JNIEnv, view: &JObject, raw: &str) -> Result<()> {
    let text = markup::render(raw);
    if text.spans.is_empty() {
        return set_text(env, view, &text.text);
    }
    let value = env.new_string(&text.text)?;
    let out = env.new_object(
        "android/text/SpannableString",
        "(Ljava/lang/CharSequence;)V",
        &[JValue::Object(&value)],
    )?;
    for (start, end, kind) in text.spans {
        env.with_local_frame(12, |env| -> Result<()> {
            let apply = |env: &mut JNIEnv, span: JObject| -> Result<()> {
                env.call_method(
                    &out,
                    "setSpan",
                    "(Ljava/lang/Object;III)V",
                    &[
                        JValue::Object(&span),
                        JValue::Int(start),
                        JValue::Int(end),
                        JValue::Int(33),
                    ],
                )?;
                Ok(())
            };
            if kind == Style::Heading {
                let size = env.new_object(
                    "android/text/style/RelativeSizeSpan",
                    "(F)V",
                    &[JValue::Float(1.16)],
                )?;
                apply(env, size)?;
            }
            let span = match kind {
                Style::Heading | Style::Strong | Style::Emphasis => env.new_object(
                    "android/text/style/StyleSpan",
                    "(I)V",
                    &[JValue::Int(if kind == Style::Emphasis { 2 } else { 1 })],
                )?,
                Style::Code => {
                    let background = env.new_object(
                        "android/text/style/BackgroundColorSpan",
                        "(I)V",
                        &[JValue::Int(0xffe9efef_u32 as i32)],
                    )?;
                    apply(env, background)?;
                    let mono = env.new_string("monospace")?;
                    env.new_object(
                        "android/text/style/TypefaceSpan",
                        "(Ljava/lang/String;)V",
                        &[JValue::Object(&mono)],
                    )?
                }
                Style::Strike => {
                    env.new_object("android/text/style/StrikethroughSpan", "()V", &[])?
                }
                Style::Quote | Style::Accent => {
                    let color = if kind == Style::Quote {
                        0xff485f70_u32
                    } else {
                        0xff08635b_u32
                    };
                    env.new_object(
                        "android/text/style/ForegroundColorSpan",
                        "(I)V",
                        &[JValue::Int(color as i32)],
                    )?
                }
            };
            apply(env, span)
        })?;
    }
    env.call_method(
        view,
        "setText",
        "(Ljava/lang/CharSequence;)V",
        &[JValue::Object(&out)],
    )?;
    Ok(())
}
