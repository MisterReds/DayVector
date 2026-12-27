//! A short feed must still leave the current attachment and Send visible.
//! Window height changes as the IME opens. Measure in dp, not display pixels.
use super::*;

#[derive(Default)]
pub(super) struct Space {
    measured: (i32, i32),
    pub(super) height: i32,
    pub(super) keyboard: bool,
}

impl Views {
    pub(super) fn measure(&mut self, env: &mut JNIEnv, a: &JObject, s: &Assistant) -> Result<()> {
        let root = self.root.as_obj();
        let h = env.call_method(root, "getHeight", "()I", &[])?.i()?;
        let w = env.call_method(root, "getWidth", "()I", &[])?.i()?;
        if h <= 0 || w <= 0 || self.space.measured == (w, h) {
            return Ok(());
        }
        let res = env
            .call_method(
                root,
                "getResources",
                "()Landroid/content/res/Resources;",
                &[],
            )?
            .l()?;
        let metrics = env
            .call_method(
                res,
                "getDisplayMetrics",
                "()Landroid/util/DisplayMetrics;",
                &[],
            )?
            .l()?;
        let density = env.get_field(&metrics, "density", "F")?.f()?.max(0.5);
        let height = (h as f32 / density).round() as i32;
        let decor = env
            .call_method(root, "getRootView", "()Landroid/view/View;", &[])?
            .l()?;
        let full = env.call_method(decor, "getHeight", "()I", &[])?.i()?;
        let keyboard = (full - h) as f32 > 120.0 * density;
        self.space = Space {
            measured: (w, h),
            height,
            keyboard,
        };
        let tiny = height < 260;
        let width = (w as f32 / density) as i32;
        let side = height < 360 && width > 530 && !tiny;
        for (name, horizontal) in [("chat_composer", tiny), ("chat_file_section", side)] {
            let el = view(env, a, root, name)?;
            int(env, &el, "setOrientation", i32::from(!horizontal))?;
        }
        // Do not replace the EditText on resize. It owns the IME composition,
        // selection, scroll and speech insertion point.
        let fill = (-1, 0.);
        for (id, (size, weight)) in [
            ("chat_file_section", if tiny { (0, 0.66) } else { fill }),
            ("chat_file_bar", if side { (0, 0.9) } else { fill }),
            ("chat_db_tools", if side { (0, 1.1) } else { fill }),
            ("chat_draft", if tiny { (0, 1.) } else { fill }),
            ("chat_buttons", if tiny { (-2, 0.) } else { fill }),
            (
                "chat_slot",
                if tiny {
                    ((density * 110.) as i32, 0.)
                } else {
                    (0, 1.)
                },
            ),
        ] {
            let el = view(env, a, root, id)?;
            let lp = env.new_object(
                "android/widget/LinearLayout$LayoutParams",
                "(IIF)V",
                &[JValue::Int(size), JValue::Int(-2), JValue::Float(weight)],
            )?;
            env.call_method(
                &el,
                "setLayoutParams",
                "(Landroid/view/ViewGroup$LayoutParams;)V",
                &[JValue::Object(&lp)],
            )?;
        }
        self.render(env, a, s)
    }
}
