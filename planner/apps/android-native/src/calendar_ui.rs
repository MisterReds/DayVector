use super::*;

impl Ui {
    pub(super) fn month(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
        at: i64,
    ) -> Result<()> {
        let month = time::month(at)?;
        let selected = time::day(at)?;
        let today = time::day(time::now())?;
        dawn::field(env, a, root, "today_date", &month.title)?;
        for (id, target) in [("day_prev", month.previous), ("day_next", month.next)] {
            if let Some(t) = target {
                self.bind(env, a, root, id, Action::Navigate(Page::Month(t)))?;
            } else {
                let button = view(env, a, root, id)?;
                int(env, &button, "setVisibility", 4)?;
            }
        }
        self.bind(
            env,
            a,
            root,
            "month_today",
            Action::Navigate(Page::Month(today.start_utc())),
        )?;
        let shortcut = view(env, a, root, "month_today")?;
        visible(env, &shortcut, selected != today)?;
        let grid = view(env, a, root, "month_grid")?;
        let range = TimeSpan::new(
            month.days[0].start_utc(),
            month.days.last().ok_or("Нет дат")?.end_utc(),
        )?;
        let hidden = store.hidden_tasks()?;
        let blocks: Vec<_> = store
            .blocks_between(range)?
            .into_iter()
            .filter(|b| !hidden.contains(&b.task_id))
            .collect();
        let tasks: std::collections::HashMap<_, _> = store
            .tasks()?
            .into_iter()
            .map(|t| (t.id.clone(), t))
            .collect();
        let mut counts = vec![0usize; month.days.len()];
        for (i, d) in month.days.iter().enumerate() {
            counts[i] = blocks
                .iter()
                .filter(|b| b.span.start_utc() < d.end_utc() && b.span.end_utc() > d.start_utc())
                .count();
        }
        for week in 0..(month.offset + month.days.len()).div_ceil(7) {
            let row = inflate(env, a, "month_row")?;
            for dow in 0..7 {
                env.with_local_frame(24, |env| -> Result<()> {
                    let key = format!("md{dow}");
                    let cell = view(env, a, &row, &key)?;
                    let pos = week * 7 + dow;
                    if pos < month.offset || pos >= month.offset + month.days.len() {
                        int(env, &cell, "setVisibility", 4)?;
                        return Ok(());
                    }
                    let i = pos - month.offset;
                    let day = month.days[i];
                    let date = day.start_utc();
                    let dots = "•".repeat(counts[i].min(3));
                    button_text(
                        env,
                        &cell,
                        &format!("{}\n{dots}", time::local(date)?.tm_mday),
                    )?;
                    if day == today && day != selected {
                        let bg = resource(env, a, "drawable", "peach")?;
                        int(env, &cell, "setBackgroundResource", bg)?;
                    } else if day != selected && counts[i] > 0 {
                        int(env, &cell, "setTextColor", 0xff047467u32 as i32)?;
                    }
                    set_bool(env, &cell, "setSelected", day == selected)?;
                    let desc = env.new_string(format!(
                        "{}{} · блоков {}",
                        if day == today { "Сегодня, " } else { "" },
                        time::day_label(date)?,
                        counts[i]
                    ))?;
                    env.call_method(
                        &cell,
                        "setContentDescription",
                        "(Ljava/lang/CharSequence;)V",
                        &[JValue::Object(&desc)],
                    )?;
                    self.clicks.push(Click {
                        button: env.new_global_ref(&cell)?,
                        action: Action::Navigate(Page::Month(date)),
                    });
                    Ok(())
                })?;
            }
            add(env, &grid, &row)?;
        }
        let header = view(env, a, root, "month_day")?;
        let mut caption = time::day_label(at)?;
        if selected == today {
            caption = format!("Сегодня · {caption}");
        }
        button_text(env, &header, &caption)?;
        self.bind(
            env,
            a,
            root,
            "month_day",
            Action::Push(if today == selected {
                Page::Today
            } else {
                Page::Day(selected.start_utc())
            }),
        )?;
        let col = view(env, a, root, "month_tasks")?;
        let mut empty = true;
        let labels = store.labels()?;
        let selected_blocks=blocks.iter().filter(|b| {
            b.span.start_utc() < selected.end_utc() && b.span.end_utc() > selected.start_utc()
        }).collect::<Vec<_>>();
        let (first,size)=self.page_controls(env,a,&col,selected_blocks.len(),24)?;
        for b in selected_blocks.into_iter().skip(first).take(size) {
            if let Some(t) = tasks.get(&b.task_id) {
                empty = false;
                let project = labels.get(&t.id).map_or("", |l| l.project.as_str());
                env.with_local_frame(32, |env| {
                    self.agenda(env, a, &col, t.into(), Some(b), project, time::now(),None)
                })?;
            }
        }
        if empty {
            let hint = new_view(env, a, "android/widget/TextView")?;
            set_text(env, &hint, "Нет планов. Нажми «+», чтобы занять время.")?;
            int(env, &hint, "setTextColor", 0xff536878u32 as i32)?;
            int(env, &hint, "setGravity", 17)?;
            env.call_method(
                &hint,
                "setPadding",
                "(IIII)V",
                &[
                    JValue::Int(8),
                    JValue::Int(30),
                    JValue::Int(8),
                    JValue::Int(24),
                ],
            )?;
            add(env, &col, &hint)?;
        }
        Ok(())
    }
}

impl Card {
    pub(super) fn calendar_event(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        let draft = self.read(env)?;
        let (begin, end) = time::event_times(draft.block, draft.deadline_utc)?;
        if !self.checkpoint(env, store, true)? {
            return Err("Сначала сохрани задачу.".into());
        }
        dawn::hide_keyboard(env, a)?;
        let action = env.new_string("android.intent.action.INSERT")?;
        let intent = env.new_object(
            "android/content/Intent",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&action)],
        )?;
        let address = env.new_string("content://com.android.calendar/events")?;
        let uri = env
            .call_static_method(
                "android/net/Uri",
                "parse",
                "(Ljava/lang/String;)Landroid/net/Uri;",
                &[JValue::Object(&address)],
            )?
            .l()?;
        let mime = env.new_string("vnd.android.cursor.dir/event")?;
        env.call_method(
            &intent,
            "setDataAndType",
            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&uri), JValue::Object(&mime)],
        )?;
        let title = env.new_string(draft.title.as_str())?;
        let key = env.new_string("title")?;
        env.call_method(
            &intent,
            "putExtra",
            "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&key), JValue::Object(&title)],
        )?;
        for (key, value) in [("beginTime", begin), ("endTime", end)] {
            let k = env.new_string(key)?;
            env.call_method(
                &intent,
                "putExtra",
                "(Ljava/lang/String;J)Landroid/content/Intent;",
                &[JValue::Object(&k), JValue::Long(value)],
            )?;
        }
        if env
            .call_method(
                a,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )
            .is_err()
        {
            if env.exception_check()? {
                env.exception_clear()?;
            }
            return Err("Не удалось открыть календарь. Проверь приложение календаря.".into());
        }
        Ok(())
    }
}
