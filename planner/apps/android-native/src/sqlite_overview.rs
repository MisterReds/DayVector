//! Bounded, human-readable projection. Only agent-visible columns enter this path.
use super::{check, Prepared, Size, R};
use planner_local_store::sqlite_preview::Table;
use serde_json::Value;
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

const LIMIT: usize = 40 * 1024;
#[derive(Default)]
struct Field {
    filled: u64,
    skipped: u64,
    categories: BTreeMap<String, u64>,
    many: bool,
    first: String,
    last: String,
}

fn sample(text: &str) -> String {
    let mut chars = text.chars();
    let mut s: String = chars
        .by_ref()
        .take(64)
        .map(|c| {
            if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    if chars.next().is_some() {
        s.push('…');
    }
    s
}
impl Field {
    fn add(&mut self, v: &Value) {
        if v.is_object() {
            self.skipped += 1;
            return;
        }
        if v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()) {
            return;
        }
        self.filled += 1;
        if let Some(s) = v.as_str() {
            if self.first.is_empty() {
                self.first = sample(s);
            }
            self.last = sample(s);
        }
        if self.many {
            return;
        }
        if v.as_str().is_some_and(|s| s.len() > 48) {
            self.many = true;
            self.categories.clear();
            return;
        }
        *self.categories.entry(v.to_string()).or_default() += 1;
        if self.categories.len() > 6 {
            self.many = true;
            self.categories.clear();
        }
    }
}

pub fn overview(tables: &[&Table], wal: bool, stop: &AtomicBool) -> R<Prepared> {
    if tables.is_empty() {
        return Err("Нет доступных таблиц.");
    }
    let mut rows = 0;
    let mut sections = Vec::new();
    let mut counts = Vec::new();
    let mut room = LIMIT - 1024;
    let mut clipped = false;
    for (i, t) in tables.iter().enumerate() {
        check(stop)?;
        let mut fields: Vec<Field> = (0..t.columns.len()).map(|_| Field::default()).collect();
        let count = t.scan_for_agent(stop, |_, cells| {
            for (f, v) in fields.iter_mut().zip(cells) {
                f.add(v);
            }
            Ok(())
        })?;
        rows += count;
        counts.push(Value::from(count));
        // Reserve space for every following table even on very wide databases.
        let cap = room / (tables.len() - i);
        let mut section = format!("\n{}. {} · строк {}\n", i + 1, t.name, count);
        if section.len() > cap {
            section = format!("\n№{} · строк {}\n", i + 1, count);
            clipped = true;
        }
        let mut append = |s: &str| {
            if section.len() + s.len() <= cap {
                section.push_str(s);
            } else {
                clipped = true;
            }
        };
        if t.partial {
            append("Часть полей скрыта.\n");
        }
        for (name, f) in t.columns.iter().zip(&fields) {
            let mut line = format!("  {name} · {}", f.filled);
            if f.skipped > 0 {
                line.push_str(&format!(" · недоступно {}", f.skipped));
            }
            append(&format!("{line}\n"));
        }
        for (name, f) in t.columns.iter().zip(&fields) {
            if !f.many && !f.categories.is_empty() && f.filled > f.categories.len() as u64 {
                let counts = f
                    .categories
                    .iter()
                    .map(|(v, n)| format!("{v} × {n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                append(&format!("  {name} · {counts}\n"));
            }
        }
        for (name, f) in t
            .columns
            .iter()
            .zip(&fields)
            .filter(|(_, f)| !f.first.is_empty())
            .take(3)
        {
            let mut line = format!("  Пример {name} · «{}»", f.first);
            if f.first != f.last {
                line.push_str(&format!(", «{}»", f.last));
            }
            append(&format!("{line}\n"));
        }
        room = room.saturating_sub(section.len());
        sections.push(section);
    }
    check(stop)?;
    let mut report=format!("Таблиц {} · строк {rows}\nЧисло рядом с полем показывает, сколько значений заполнено. Примеры сокращены.\n",tables.len());
    if wal {
        report.push_str("Журнал WAL не включён.\n");
    }
    if clipped {
        report.push_str("Часть имён, полей или примеров опущена из-за размера отчёта.\n");
    }
    report.push_str(&sections.concat());
    if report.len() > LIMIT {
        return Err("Слишком много таблиц для обзора. Выбери одну базу.");
    }
    Ok(Prepared {
        fingerprint: None,
        size: Size {
            rows,
            parts: 1,
            bytes: report.len() as u64,
        },
        counts,
        blocks: None,
        overview: Some(report),
    })
}

/// A local, searchable transcript. Keep text complete and escape control
/// characters so multiline notes cannot introduce spurious record boundaries.
pub fn export_text(
    mut out: impl std::io::Write,
    tables: &[&Table],
    wal: bool,
    stop: &AtomicBool,
) -> R<u64> {
    const SAVE: &str = "Не удалось записать TXT. Проверь свободное место.";
    check(stop)?;
    if tables.is_empty() {
        return Err("Нет таблиц для выгрузки.");
    }
    writeln!(out,"DayVector · SQLite · таблиц {}\nВсе строки доступных таблиц. Двоичные данные и скрытые поля исключены.",tables.len()).map_err(|_|SAVE)?;
    if wal {
        writeln!(out, "Журнал WAL не включён.").map_err(|_| SAVE)?;
    }
    let mut total = 0;
    for (i, t) in tables.iter().enumerate() {
        check(stop)?;
        writeln!(out, "\n=== {}. {} ===", i + 1, t.name).map_err(|_| SAVE)?;
        if t.partial {
            writeln!(out, "Часть полей скрыта.").map_err(|_| SAVE)?;
        }
        let count = t.scan_for_agent(stop, |n, cells| {
            writeln!(out, "\n[{}.{n}]", i + 1).map_err(|_| SAVE)?;
            for (name, cell) in t.columns.iter().zip(cells) {
                write!(out, "{name} = ").map_err(|_| SAVE)?;
                if cell.is_object() {
                    out.write_all("[значение недоступно]".as_bytes())
                        .map_err(|_| SAVE)?;
                } else {
                    serde_json::to_writer(&mut out, cell).map_err(|_| SAVE)?;
                }
                out.write_all(b"\n").map_err(|_| SAVE)?;
            }
            Ok(())
        })?;
        writeln!(out, "\nСтрок в таблице · {count}").map_err(|_| SAVE)?;
        total += count;
    }
    check(stop)?;
    writeln!(out, "\nВсего строк · {total}").map_err(|_| SAVE)?;
    out.flush().map_err(|_| SAVE)?;
    Ok(total)
}
