use super::*;
use planner_domain::{Task, TimeBlock};

pub(super) fn hide_keyboard(env: &mut JNIEnv<'_>, a: &JObject<'_>) -> Result<()> {
    let target = env
        .call_method(a, "getCurrentFocus", "()Landroid/view/View;", &[])?
        .l()?;
    if !target.is_null() {
        let token = env
            .call_method(&target, "getWindowToken", "()Landroid/os/IBinder;", &[])?
            .l()?;
        let name = env.new_string("input_method")?;
        let ime = env
            .call_method(
                a,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[JValue::Object(&name)],
            )?
            .l()?;
        env.call_method(
            &ime,
            "hideSoftInputFromWindow",
            "(Landroid/os/IBinder;I)Z",
            &[JValue::Object(&token), JValue::Int(0)],
        )?;
    }
    Ok(())
}

pub(super) fn focus(env: &mut JNIEnv<'_>, a: &JObject<'_>, target: &JObject<'_>) -> Result<()> {
    env.call_method(target, "requestFocus", "()Z", &[])?;
    let name = env.new_string("input_method")?;
    let ime = env
        .call_method(
            a,
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            &[JValue::Object(&name)],
        )?
        .l()?;
    env.call_method(
        &ime,
        "showSoftInput",
        "(Landroid/view/View;I)Z",
        &[JValue::Object(target), JValue::Int(1)],
    )?;
    Ok(())
}

pub(super) fn sheet(
    env: &mut JNIEnv<'_>,
    a: &JObject<'_>,
    root: &JObject<'_>,
    quick: bool,
) -> Result<()> {
    for key in ["quick_chips", "expand"] {
        let v = view(env, a, root, key)?;
        visible(env, &v, quick)?;
    }
    for key in ["details", "project_fields", "task_done"] {
        let v = view(env, a, root, key)?;
        visible(env, &v, !quick)?;
    }
    let save = view(env, a, root, "save_task")?;
    button_text(
        env,
        &save,
        if quick {
            "Добавить"
        } else {
            "Сохранить"
        },
    )?;
    let panel = view(env, a, root, "panel")?;
    let params = env
        .call_method(
            &panel,
            "getLayoutParams",
            "()Landroid/view/ViewGroup$LayoutParams;",
            &[],
        )?
        .l()?;
    env.set_field(
        &params,
        "height",
        "I",
        JValue::Int(if quick { -2 } else { -1 }),
    )?;
    env.call_method(
        &panel,
        "setLayoutParams",
        "(Landroid/view/ViewGroup$LayoutParams;)V",
        &[JValue::Object(&params)],
    )?;
    int(
        env,
        root,
        "setBackgroundColor",
        if quick {
            0x9910263bu32 as i32
        } else {
            0xfffcfbf8u32 as i32
        },
    )?;
    Ok(())
}

pub(super) fn overlay(env: &mut JNIEnv<'_>, a: &JObject<'_>, root: &JObject<'_>) -> Result<()> {
    let lp = env.new_object(
        "android/view/ViewGroup$LayoutParams",
        "(II)V",
        &[JValue::Int(-1), JValue::Int(-1)],
    )?;
    env.call_method(
        a,
        "addContentView",
        "(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V",
        &[JValue::Object(root), JValue::Object(&lp)],
    )?;
    let title = view(env, a, root, "task_title")?;
    focus(env, a, &title)
}

pub(super) fn field(
    env: &mut JNIEnv<'_>,
    a: &JObject<'_>,
    root: &JObject<'_>,
    key: &str,
    value: &str,
) -> Result<()> {
    let v = view(env, a, root, key)?;
    set_text(env, &v, value)
}

pub(super) fn progress(
    env: &mut JNIEnv<'_>,
    a: &JObject<'_>,
    root: &JObject<'_>,
    key: &str,
    n: usize,
) -> Result<()> {
    let v = view(env, a, root, key)?;
    int(env, &v, "setProgress", n.min(100) as i32)
}

impl Ui {
    pub(super) fn agenda(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        parent: &JObject<'_>,
        t: &Task,
        block: Option<&TimeBlock>,
        info: &str,
        now: i64,
    ) -> Result<()> {
        let active =
            block.is_some_and(|b| !t.done && b.span.start_utc() <= now && now < b.span.end_utc());
        let root = inflate(env, a, if active { "current" } else { "agenda" })?;
        let open = view(env, a, &root, "row_open")?;
        button_text(env, &open, &t.title)?;
        if t.done {
            let flags = env.call_method(&open, "getPaintFlags", "()I", &[])?.i()?;
            int(env, &open, "setPaintFlags", flags | 16)?;
            int(env, &open, "setTextColor", 0xff536878u32 as i32)?;
        }
        if let Some(b) = block {
            field(
                env,
                a,
                &root,
                "row_start",
                &time::clock(b.span.start_utc())?,
            )?;
            field(env, a, &root, "row_end", &time::clock(b.span.end_utc())?)?;
            if active {
                let mins = (b.span.end_utc() - now + 59) / 60;
                field(
                    env,
                    a,
                    &root,
                    "now_label",
                    &format!("СЕЙЧАС    ·    Ещё {mins} мин"),
                )?;
            }
        } else {
            let gutter = view(env, a, &root, "row_start")?;
            let p = env
                .call_method(&gutter, "getParent", "()Landroid/view/ViewParent;", &[])?
                .l()?;
            visible(env, &p, false)?;
        }
        let note = view(env, a, &root, "row_info")?;
        visible(env, &note, !info.is_empty())?;
        set_text(env, &note, info)?;
        let tick = view(env, a, &root, "row_tick")?;
        let id = resource(
            env,
            a,
            "drawable",
            if t.done {
                "done"
            } else if active {
                "light_ring"
            } else {
                "ring"
            },
        )?;
        env.call_method(
            &tick,
            "setCompoundDrawablesWithIntrinsicBounds",
            "(IIII)V",
            &[
                JValue::Int(id),
                JValue::Int(0),
                JValue::Int(0),
                JValue::Int(0),
            ],
        )?;
        let desc = env.new_string(format!(
            "{}: {}",
            if t.done {
                "Вернуть в работу"
            } else {
                "Завершить"
            },
            t.title
        ))?;
        env.call_method(
            &tick,
            "setContentDescription",
            "(Ljava/lang/CharSequence;)V",
            &[JValue::Object(&desc)],
        )?;
        self.clicks.push(Click {
            button: env.new_global_ref(tick)?,
            action: Action::Complete(t.id.clone(), !t.done),
        });
        self.clicks.push(Click {
            button: env.new_global_ref(open)?,
            action: Action::Push(Page::Card(Some(t.id.clone()))),
        });
        add(env, parent, &root)
    }
}
