use super::*;
use planner_local_store::{Labels, PlanningEdit};
use std::collections::{BTreeMap, HashMap};

pub(super) enum Rule {
    Fixed(time::Cadence),
    Selected,
    Interval,
}

impl Rule {
    pub(super) fn read(
        &self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        panel: &JObject<'_>,
    ) -> Result<time::Cadence> {
        Ok(match self {
            Self::Fixed(rule) => *rule,
            Self::Selected => {
                let mut mask = [false; 7];
                for (i, flag) in mask.iter_mut().enumerate() {
                    *flag = env.with_local_frame(14, |env| -> Result<bool> {
                        let button = named_ref(env, a, panel, &format!("rday{i}"))?;
                        checked(env, &button)
                    })?;
                }
                time::Cadence::Days(mask)
            }
            Self::Interval => {
                let field = named_ref(env, a, panel, "interval_days")?;
                time::Cadence::Interval(
                    text(env, &field)?
                        .trim()
                        .parse()
                        .map_err(|_| "Укажи интервал в днях.")?,
                )
            }
        })
    }
}

pub(super) struct Extra {
    pub separate: bool,
    pub start: GlobalRef,
    pub minutes: GlobalRef,
    pick: GlobalRef,
    clear: GlobalRef,
}

impl Card {
    pub(super) fn repeat(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        cadence: time::Cadence,
        count: &GlobalRef,
    ) -> Result<()> {
        let first = time::parse(&text(env, &self.start)?)?.ok_or("Задай начало первого блока.")?;
        let minutes = text(env, &self.minutes)?;
        let duration = minutes
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|v| (1..=1440).contains(v))
            .ok_or("Укажи от 1 до 1440 минут.")?;
        let n = text(env, count)?
            .trim()
            .parse::<usize>()
            .map_err(|_| "Укажи число повторов.")?;
        let mut occupied = Vec::new();
        for row in &self.extra {
            let at = time::parse(&text(env, &row.start)?)?
                .ok_or("Сначала сохрани или заполни пустой блок.")?;
            occupied.push(at);
        }
        let rows = time::repeats(first, cadence, n, &occupied)?;
        let separate = checked(env, &self.split_repeats)?;
        for start in rows {
            env.with_local_frame(32, |env| {
                self.extra(env, a, &start, &duration.to_string(), separate)
            })?;
        }
        Ok(())
    }

    pub(super) fn extra(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        start: &str,
        minutes: &str,
        separate: bool,
    ) -> Result<()> {
        let root = inflate(env, a, "extra_block")?;
        let label = view(env, a, &root, "extra_label")?;
        let caption = if separate {
            format!(
                "Отдельная задача · повтор {}",
                1 + self.extra.iter().filter(|r| r.separate).count()
            )
        } else {
            format!(
                "Блок {}",
                2 + self.extra.iter().filter(|r| !r.separate).count()
            )
        };
        set_text(env, &label, &caption)?;
        let get = |env: &mut JNIEnv<'_>, id| named_ref(env, a, &root, id);
        let row = Extra {
            separate,
            start: get(env, "extra_start")?,
            minutes: get(env, "extra_minutes")?,
            pick: get(env, "extra_pick")?,
            clear: get(env, "extra_clear")?,
        };
        set_text(env, row.start.as_obj(), start)?;
        set_text(env, row.minutes.as_obj(), minutes)?;
        add(env, self.more.as_obj(), &root)?;
        self.extra.push(row);
        Ok(())
    }
    pub(super) fn extra_action(
        &self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
    ) -> Result<Option<picker::Picker>> {
        for b in &self.extra {
            if checked(env, &b.pick)? {
                set_bool(env, b.pick.as_obj(), "setChecked", false)?;
                return Ok(Some(picker::Picker::show(
                    env,
                    a,
                    picker::Field::BlockStart,
                    b.start.clone(),
                )?));
            }
            if checked(env, &b.clear)? {
                set_bool(env, b.clear.as_obj(), "setChecked", false)?;
                set_text(env, b.start.as_obj(), "")?;
                set_text(env, b.minutes.as_obj(), "")?;
            }
        }
        Ok(None)
    }
    pub(super) fn planning(&self, env: &mut JNIEnv<'_>) -> Result<PlanningEdit<'_>> {
        let labels = Labels::parse(&text(env, &self.project)?, &text(env, &self.tags)?)?;
        let mut additional = Vec::new();
        for (index, row) in self.extra.iter().enumerate() {
            let start = text(env, &row.start)?;
            let minutes = text(env, &row.minutes)?;
            if start.trim().is_empty() && minutes.trim().is_empty() {
                additional.push(None);
                continue;
            }
            let t = time::parse(&start)?
                .ok_or_else(|| format!("Блок {} — укажи начало.", index + 2))?;
            let n = minutes
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|v| (1..=1440).contains(v))
                .ok_or_else(|| format!("Блок {} — укажи от 1 до 1440 минут.", index + 2))?;
            additional.push(Some(TimeSpan::new(t, t + n * 60)?));
        }
        Ok(PlanningEdit {
            expected: &self.original_blocks,
            additional,
            labels,
        })
    }
}

fn tag_color(name: &str) -> i32 {
    let hash = name
        .to_lowercase()
        .bytes()
        .fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
    [
        0xff1749ad_u32,
        0xff8543a3,
        0xffae3817,
        0xff00725b,
        0xffa4255a,
        0xff066781,
    ][hash % 6] as i32
}
impl Ui {
    fn option(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        column: &JObject<'_>,
        label: &str,
        page: Page,
        color: i32,
    ) -> Result<()> {
        let heading = matches!(page, Page::Today | Page::Day(_));
        let v = inflate(env, a, if heading { "week_heading" } else { "task_row" })?;
        if page == Page::Today {
            set_bool(env, &v, "setSelected", true)?;
        }
        button_text(env, &v, label)?;
        int(env, &v, "setTextColor", color)?;
        add(env, column, &v)?;
        self.clicks.push(Click {
            button: env.new_global_ref(v)?,
            action: Action::Navigate(page),
        });
        Ok(())
    }
    pub(super) fn week(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
        at: i64,
    ) -> Result<()> {
        let days = time::week(at)?;
        let actual = time::day(time::now())?;
        let from = days[0].start_utc();
        let to = days[6].end_utc();
        let title = view(env, a, root, "day_title")?;
        set_text(env, &title, "Неделя")?;
        let range = view(env, a, root, "today_date")?;
        let left = time::local(from)?;
        let right = time::local(to - 1)?;
        set_text(
            env,
            &range,
            &format!(
                "{:02}.{:02} — {:02}.{:02}.{}",
                left.tm_mday,
                left.tm_mon + 1,
                right.tm_mday,
                right.tm_mon + 1,
                right.tm_year + 1900
            ),
        )?;
        for (key, p) in [
            ("day_prev", Page::Week(time::week(from - 1)?[0].start_utc())),
            ("day_next", Page::Week(to)),
        ] {
            self.bind(env, a, root, key, Action::Navigate(p))?;
        }
        let hidden = store.hidden_tasks()?;
        let tasks: HashMap<_, _> = store
            .tasks()?
            .into_iter()
            .filter(|t| !hidden.contains(&t.id))
            .map(|t| (t.id.clone(), t))
            .collect();
        let blocks = store.blocks_between(TimeSpan::new(from, to)?)?;
        let col = view(env, a, root, "week_rows")?;
        let selected = time::day(at)?;
        let labels = store.labels()?;
        let mut minutes = [0usize; 7];
        for (i, day) in days.iter().enumerate() {
            for b in &blocks {
                if tasks.contains_key(&b.task_id) {
                    minutes[i] += ((b.span.end_utc().min(day.end_utc())
                        - b.span.start_utc().max(day.start_utc()))
                    .max(0)
                        / 60) as usize;
                }
            }
        }
        let peak = minutes.iter().copied().max().unwrap_or(0).max(1);
        for (i, d) in days.into_iter().enumerate() {
            let date = time::local(d.start_utc())?;
            let key = format!("wd{i}");
            let v = view(env, a, root, &key)?;
            button_text(
                env,
                &v,
                &format!(
                    "{}\n{}",
                    ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"][i],
                    date.tm_mday
                ),
            )?;
            set_bool(env, &v, "setSelected", d == selected)?;
            self.bind(
                env,
                a,
                root,
                &key,
                Action::Navigate(Page::Week(d.start_utc())),
            )?;
            dawn::progress(env, a, root, &format!("load{i}"), minutes[i] * 100 / peak)?;
            if d.start_utc() < selected.start_utc() {
                continue;
            }
            let hits: Vec<_> = blocks
                .iter()
                .filter(|b| {
                    b.span.start_utc() < d.end_utc()
                        && b.span.end_utc() > d.start_utc()
                        && tasks.contains_key(&b.task_id)
                })
                .collect();
            let label = time::day_label(d.start_utc())?;
            let short = label.replace(
                &format!(" {}", time::local(d.start_utc())?.tm_year + 1900),
                "",
            );
            let deadlines=store.deadlines(d)?.len();
            let mut suffix=if hits.is_empty() && deadlines==0{"  ·  Свободно".to_owned()}else{String::new()};
            if hits.len()>8{suffix.push_str(&format!(" · блоков {}",hits.len()));}
            if deadlines>0{suffix.push_str(&format!(" · сроков {deadlines}"));}
            let caption = format!(
                "{}{short}{suffix}",
                if actual == d {
                    "Сегодня · "
                } else {
                    ""
                }
            );
            self.option(
                env,
                a,
                &col,
                &caption,
                if d == actual {
                    Page::Today
                } else {
                    Page::Day(d.start_utc())
                },
                if d == actual {
                    0xff112b42u32 as i32
                } else {
                    0xff475569u32 as i32
                },
            )?;
            for b in hits.into_iter().take(8) {
                let t = &tasks[&b.task_id];
                let start = time::clock(b.span.start_utc().max(d.start_utc()))?;
                let duration = (b.span.end_utc().min(d.end_utc())
                    - b.span.start_utc().max(d.start_utc()))
                    / 60;
                let length = match duration % 60 {
                    0 => format!("{} ч", duration / 60),
                    _ => format!("{duration} мин"),
                };
                env.with_local_frame(32, |env| -> Result<()> {
                    let row = inflate(env, a, "week_row")?;
                    dawn::field(env, a, &row, "hour", &start)?;
                    dawn::field(env, a, &row, "duration", &length)?;
                    let accent = view(env, a, &row, "accent")?;
                    let color = labels
                        .get(&t.id)
                        .map(|l| tag_color(&l.project))
                        .unwrap_or(0xffb9761au32 as i32);
                    int(env, &accent, "setBackgroundColor", color)?;
                    let btn = view(env, a, &row, "week_task")?;
                    button_text(
                        env,
                        &btn,
                        &format!("{}{}", if t.done { "✓ " } else { "" }, t.title),
                    )?;
                    self.bind(
                        env,
                        a,
                        &row,
                        "week_task",
                        Action::Push(Page::Card(Some(t.id.clone()))),
                    )?;
                    add(env, &col, &row)
                })?;
            }
        }
        Ok(())
    }
    pub(super) fn categories(
        &mut self,
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        root: &JObject<'_>,
        store: &Store,
    ) -> Result<()> {
        let col = view(env, a, root, "collection_items")?;
        let title = view(env, a, root, "collection_title")?;
        set_text(env, &title, "Фильтры")?;
        let back = view(env, a, root, "settings_back")?;
        button_text(env, &back, "‹  Входящие")?;
        self.bind(env, a, root, "settings_back", Action::Navigate(Page::Inbox))?;
        let info = view(env, a, root, "collection_info")?;
        let mut options = BTreeMap::new();
        let hidden = store.hidden_tasks()?;
        for (id, l) in store.labels()? {
            if hidden.contains(&id) {
                continue;
            }
            if !l.project.is_empty() {
                options.insert((false, l.project.to_lowercase()), l.project);
            }
            for t in l.tags {
                options.insert((true, t.to_lowercase()), t);
            }
        }
        set_text(
            env,
            &info,
            if options.is_empty() {
                "Укажи проект или теги в карточке задачи."
            } else {
                "Выбери проект или тег. В результатах видны и завершённые задачи."
            },
        )?;
        let (first,size)=self.page_controls(env,a,&col,options.len(),48)?;
        for ((tag, _), name) in options.into_iter().skip(first).take(size) {
            let (caption, color) = if tag {
                (format!("●  #{name}"), tag_color(&name))
            } else {
                (format!("Проект · {name}"), 0xff1d4ed8u32 as i32)
            };
            env.with_local_frame(16, |env| {
                self.option(env, a, &col, &caption, Page::Filtered(tag, name), color)
            })?;
        }
        Ok(())
    }
    pub(super) fn badges(
        env: &mut JNIEnv<'_>,
        a: &JObject<'_>,
        col: &JObject<'_>,
        l: &Labels,
    ) -> Result<()> {
        let mut line = String::new();
        let mut ranges = Vec::new();
        for (value, color) in std::iter::once((l.project.clone(), 0xff1d4ed8u32 as i32))
            .chain(l.tags.iter().map(|t| (format!("●  #{t}"), tag_color(t))))
        {
            if value.is_empty() {
                continue;
            }
            if !line.is_empty() {
                line.push_str("    ");
            }
            // Android spans are indexed by UTF-16 code unit, including supplementary characters.
            let begin = line.encode_utf16().count() as i32;
            line.push_str(&value);
            ranges.push((begin, line.encode_utf16().count() as i32, color));
        }
        let title = env.new_string(line)?;
        let styled = env.new_object(
            "android/text/SpannableString",
            "(Ljava/lang/CharSequence;)V",
            &[JValue::Object(&title)],
        )?;
        for (start, end, color) in ranges {
            let style = env.new_object(
                "android/text/style/ForegroundColorSpan",
                "(I)V",
                &[JValue::Int(color)],
            )?;
            env.call_method(
                &styled,
                "setSpan",
                "(Ljava/lang/Object;III)V",
                &[
                    JValue::Object(&style),
                    JValue::Int(start),
                    JValue::Int(end),
                    JValue::Int(33),
                ],
            )?;
        }
        let v = inflate(env, a, "task_badges")?;
        env.call_method(
            &v,
            "setText",
            "(Ljava/lang/CharSequence;)V",
            &[JValue::Object(&styled)],
        )?;
        add(env, col, &v)
    }
}
