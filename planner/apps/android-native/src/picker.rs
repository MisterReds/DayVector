use super::{screens, time, Result};
use jni::{
    objects::{GlobalRef, JObject, JValue},
    JNIEnv,
};

#[derive(Clone, Copy)]
pub enum Field {
    Deadline,
    BlockStart,
}

pub struct Picker {
    dialog: GlobalRef,
    date: GlobalRef,
    clock: GlobalRef,
    confirm: GlobalRef,
    cancel: GlobalRef,
    error: GlobalRef,
    target: GlobalRef,
}

impl Picker {
    pub fn show(
        env: &mut JNIEnv<'_>,
        activity: &JObject<'_>,
        field: Field,
        target: GlobalRef,
    ) -> Result<Self> {
        let content = screens::inflate(env, activity, "date_time_picker")?;
        let get = |env: &mut JNIEnv<'_>, name| screens::named_ref(env, activity, &content, name);
        let date = get(env, "picker_date")?;
        let clock = get(env, "picker_time")?;
        let confirm = get(env, "picker_confirm")?;
        let cancel = get(env, "picker_cancel")?;
        let error = get(env, "picker_error")?;
        let heading = get(env, "picker_heading")?;
        screens::set_text(
            env,
            heading.as_obj(),
            match field {
                Field::Deadline => "Дедлайн",
                Field::BlockStart => "Начало блока",
            },
        )?;
        let existing = screens::text(env, &target)?;
        let t = time::local(
            time::parse(&existing)
                .unwrap_or(None)
                .unwrap_or_else(time::now),
        )?;
        env.call_method(
            date.as_obj(),
            "updateDate",
            "(III)V",
            &[
                JValue::Int(t.tm_year + 1900),
                JValue::Int(t.tm_mon),
                JValue::Int(t.tm_mday),
            ],
        )?;
        let yes = env
            .call_static_method(
                "java/lang/Boolean",
                "valueOf",
                "(Z)Ljava/lang/Boolean;",
                &[JValue::Bool(1)],
            )?
            .l()?;
        env.call_method(
            clock.as_obj(),
            "setIs24HourView",
            "(Ljava/lang/Boolean;)V",
            &[JValue::Object(&yes)],
        )?;
        screens::int(env, clock.as_obj(), "setHour", t.tm_hour)?;
        screens::int(env, clock.as_obj(), "setMinute", t.tm_min)?;

        let dialog = env.new_object(
            "android/app/Dialog",
            "(Landroid/content/Context;)V",
            &[JValue::Object(activity)],
        )?;
        env.call_method(
            &dialog,
            "setContentView",
            "(Landroid/view/View;)V",
            &[JValue::Object(&content)],
        )?;
        let global = env.new_global_ref(&dialog)?;
        env.call_method(&dialog, "show", "()V", &[])?;
        let window = env
            .call_method(&dialog, "getWindow", "()Landroid/view/Window;", &[])?
            .l()?;
        env.call_method(
            &window,
            "setLayout",
            "(II)V",
            &[JValue::Int(-1), JValue::Int(-2)],
        )?;
        Ok(Self {
            dialog: global,
            date,
            clock,
            confirm,
            cancel,
            error,
            target,
        })
    }

    // Returns true once Android closed this dialog or the operation succeeded.
    pub fn check(&self, env: &mut JNIEnv<'_>) -> Result<bool> {
        let dialog = self.dialog.as_obj();
        if !env.call_method(dialog, "isShowing", "()Z", &[])?.z()? {
            return Ok(true);
        }
        if screens::checked(env, &self.cancel)? {
            env.call_method(dialog, "dismiss", "()V", &[])?;
            return Ok(true);
        }
        if !screens::checked(env, &self.confirm)? {
            return Ok(false);
        }
        screens::set_bool(env, self.confirm.as_obj(), "setChecked", false)?;
        // Commit NumberPicker's typed values in addition to spinner changes.
        env.call_method(self.date.as_obj(), "clearFocus", "()V", &[])?;
        env.call_method(self.clock.as_obj(), "clearFocus", "()V", &[])?;
        let get = |env: &mut JNIEnv<'_>, v: &GlobalRef, name| -> Result<i32> {
            Ok(env.call_method(v.as_obj(), name, "()I", &[])?.i()?)
        };
        let date = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            get(env, &self.date, "getYear")?,
            get(env, &self.date, "getMonth")? + 1,
            get(env, &self.date, "getDayOfMonth")?,
            get(env, &self.clock, "getHour")?,
            get(env, &self.clock, "getMinute")?
        );
        if let Err(error) = time::parse(&date) {
            screens::set_text(env, self.error.as_obj(), &error.to_string())?;
            return Ok(false);
        }
        screens::set_text(env, self.target.as_obj(), &date)?;
        env.call_method(dialog, "dismiss", "()V", &[])?;
        Ok(true)
    }
}
