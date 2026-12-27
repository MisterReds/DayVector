use super::Result;
use planner_domain::TimeSpan;

pub(super) fn local(utc: i64) -> Result<libc::tm> {
    let utc = utc as libc::time_t;
    let mut out = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::localtime_r(&utc, out.as_mut_ptr()) }.is_null() {
        return Err("Неверное время.".into());
    }
    Ok(unsafe { out.assume_init() })
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn day(at: i64) -> Result<TimeSpan> {
    let mut l = local(at)?;
    l.tm_hour = 0;
    l.tm_min = 0;
    l.tm_sec = 0;
    l.tm_isdst = -1;
    let start = unsafe { libc::mktime(&mut l) } as i64;
    l.tm_mday += 1;
    l.tm_hour = 0;
    l.tm_isdst = -1;
    let end = unsafe { libc::mktime(&mut l) } as i64;
    Ok(TimeSpan::new(start, end)?)
}

pub fn format(utc: i64) -> Result<String> {
    let l = local(utc)?;
    Ok(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        l.tm_year + 1900,
        l.tm_mon + 1,
        l.tm_mday,
        l.tm_hour,
        l.tm_min
    ))
}

pub fn short_date(utc: i64) -> Result<String> {
    let l = local(utc)?;
    Ok(format!(
        "{:02}.{:02}.{} в {:02}:{:02}",
        l.tm_mday,
        l.tm_mon + 1,
        l.tm_year + 1900,
        l.tm_hour,
        l.tm_min
    ))
}

pub fn clock(utc: i64) -> Result<String> {
    let l = local(utc)?;
    Ok(format!("{:02}:{:02}", l.tm_hour, l.tm_min))
}

pub fn parse(text: &str) -> Result<Option<i64>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let invalid = "Дата и время: ГГГГ-ММ-ДД ЧЧ:ММ.";
    if !text.is_ascii()
        || text.len() != 16
        || &text[4..5] != "-"
        || &text[7..8] != "-"
        || &text[10..11] != " "
        || &text[13..14] != ":"
    {
        return Err(invalid.into());
    }
    let num = |s: &str| s.parse::<i32>().map_err(|_| invalid);
    let y = num(&text[..4])?;
    if !(2000..=2099).contains(&y) {
        return Err("Выбери год с 2000 по 2099.".into());
    }
    let mut l = local(0)?;
    l.tm_year = y - 1900;
    l.tm_mon = num(&text[5..7])? - 1;
    l.tm_mday = num(&text[8..10])?;
    l.tm_hour = num(&text[11..13])?;
    l.tm_min = num(&text[14..16])?;
    l.tm_sec = 0;
    l.tm_isdst = -1;
    let utc = unsafe { libc::mktime(&mut l) } as i64;
    if format(utc)? != text {
        return Err("Такой даты или времени нет.".into());
    }
    Ok(Some(utc))
}

pub fn day_label(at: i64) -> Result<String> {
    date_label(at, false)
}
pub fn heading_date(at: i64) -> Result<String> {
    date_label(at, true)
}
fn date_label(at: i64, short: bool) -> Result<String> {
    let t = local(at)?;
    const MONTHS: [&str; 12] = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ];
    const DAYS: [&str; 7] = [
        "воскресенье",
        "понедельник",
        "вторник",
        "среда",
        "четверг",
        "пятница",
        "суббота",
    ];
    let month = MONTHS.get(t.tm_mon as usize).ok_or("Неверный месяц.")?;
    if short {
        let day = ["Вс", "Пн", "Вт", "Ср", "Чт", "Пт", "Сб"]
            .get(t.tm_wday as usize)
            .ok_or("Неверный день недели.")?;
        let year = if t.tm_year == local(now())?.tm_year {
            String::new()
        } else {
            format!(" {}", t.tm_year + 1900)
        };
        return Ok(format!("{day}, {} {month}{year}", t.tm_mday));
    }
    let day = DAYS
        .get(t.tm_wday as usize)
        .ok_or("Неверный день недели.")?;
    Ok(format!(
        "{} {} {}, {}",
        t.tm_mday,
        month,
        t.tm_year + 1900,
        day
    ))
}

/// Local calendar days, including weeks spanning a DST transition.
pub fn week(at: i64) -> Result<Vec<TimeSpan>> {
    let mut current = day(at)?;
    for _ in 0..(local(at)?.tm_wday + 6) % 7 {
        current = day(current.start_utc() - 1)?;
    }
    let mut days = Vec::with_capacity(7);
    for _ in 0..7 {
        days.push(current);
        current = day(current.end_utc())?;
    }
    Ok(days)
}

#[derive(Clone, Copy)]
pub enum Cadence {
    Daily,
    Weekdays,
    Weekly,
    Days([bool; 7]),
    Interval(u8),
}

/// Build all rows before touching the form. Keep wall time across DST changes.
pub fn repeats(
    first: i64,
    cadence: Cadence,
    count: usize,
    occupied: &[i64],
) -> Result<Vec<String>> {
    if count == 0 || count > 15usize.saturating_sub(occupied.len()) {
        return Err("Укажи число повторов от 1 до 15. Всего доступно 16 блоков.".into());
    }
    let step = match cadence {
        Cadence::Interval(n @ 1..=90) => n,
        Cadence::Interval(_) => return Err("Интервал от 1 до 90 дней.".into()),
        Cadence::Days(mask) if !mask.contains(&true) => {
            return Err("Выбери хотя бы один день недели.".into())
        }
        Cadence::Weekly => 7,
        _ => 1,
    };
    let clock = clock(first)?;
    let mut date = day(first)?;
    let mut rows = Vec::with_capacity(count);
    while rows.len() < count {
        for _ in 0..step {
            date = day(date.end_utc())?;
        }
        let start = date.start_utc();
        if matches!(cadence, Cadence::Weekdays) && matches!(local(start)?.tm_wday, 0 | 6) {
            continue;
        }
        if let Cadence::Days(mask) = cadence {
            if !mask[((local(start)?.tm_wday + 6) % 7) as usize] {
                continue;
            }
        }
        let label = format!("{} {clock}", &format(start)?[..10]);
        let at = parse(&label)
            .map_err(|_| format!("Время {label} недоступно. Измени начало или число повторов."))?
            .ok_or("Укажи начало блока.")?;
        if !occupied.contains(&at) {
            rows.push(label);
        }
    }
    Ok(rows)
}

pub struct Month {
    pub days: Vec<TimeSpan>,
    pub offset: usize,
    pub title: String,
    pub previous: Option<i64>,
    pub next: Option<i64>,
}

pub fn month(at: i64) -> Result<Month> {
    const NAMES: [&str; 12] = [
        "Январь",
        "Февраль",
        "Март",
        "Апрель",
        "Май",
        "Июнь",
        "Июль",
        "Август",
        "Сентябрь",
        "Октябрь",
        "Ноябрь",
        "Декабрь",
    ];
    let anchor = local(at)?;
    let year = anchor.tm_year + 1900;
    let m = anchor.tm_mon;
    let mut first = day(at)?;
    while local(first.start_utc())?.tm_mday > 1 {
        first = day(first.start_utc() - 1)?;
    }
    let offset = ((local(first.start_utc())?.tm_wday + 6) % 7) as usize;
    let mut days = Vec::new();
    let mut d = first;
    while local(d.start_utc())?.tm_mon == m {
        days.push(d);
        d = day(d.end_utc())?;
    }
    let previous = if (year, m) > (2000, 0) {
        let last = local(first.start_utc() - 1)?.tm_mday;
        let mut prev = day(first.start_utc() - 1)?;
        for _ in anchor.tm_mday..last {
            prev = day(prev.start_utc() - 1)?;
        }
        Some(prev.start_utc())
    } else {
        None
    };
    let next = if (year, m) < (2099, 11) {
        let next_month = local(d.start_utc())?.tm_mon;
        for _ in 1..anchor.tm_mday {
            if local(d.end_utc())?.tm_mon != next_month {
                break;
            }
            d = day(d.end_utc())?;
        }
        Some(d.start_utc())
    } else {
        None
    };
    Ok(Month {
        days,
        offset,
        title: format!("{} {year}", NAMES[m as usize]),
        previous,
        next,
    })
}

/// CalendarContract event times are expressed in milliseconds since the Unix epoch.
pub fn event_times(block: Option<TimeSpan>, deadline: Option<i64>) -> Result<(i64, i64)> {
    let (start, end) = if let Some(b) = block {
        (b.start_utc(), b.end_utc())
    } else {
        let at = deadline.ok_or("Задай время в расписании или срок.")?;
        (at, at.checked_add(1800).ok_or("Проверь срок.")?)
    };
    Ok((
        start.checked_mul(1000).ok_or("Проверь начало.")?,
        end.checked_mul(1000).ok_or("Проверь окончание.")?,
    ))
}
