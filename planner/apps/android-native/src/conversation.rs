//! Compose the request separately from the transcript. SQLite selections can be used for follow-up questions.
#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub key: String,
    pub targets: Vec<planner_domain::PlanTarget>,
    pub title: String,
    pub text: String,
}
#[derive(Default, Clone)]
pub struct Draft {
    pub text: String,
    pub items: Vec<Item>,
    pub file: Option<std::sync::Arc<crate::document::Document>>,
}
impl Draft {
    pub fn targets(&self) -> impl Iterator<Item = &planner_domain::PlanTarget> {
        // A day and an individually selected time block may overlap.
        let mut seen = std::collections::HashSet::new();
        self.items
            .iter()
            .flat_map(|i| &i.targets)
            .filter(move |t| seen.insert((&t.task_id, &t.block_id)))
    }
    pub fn caption(&self) -> String {
        let items = match self.items.as_slice() {
            [] => String::new(),
            [one] => one.title.clone(),
            [one, rest @ ..] => format!("{} · ещё {}", one.title, rest.len()),
        };
        match &self.file {
            Some(f) if f.archive.as_ref().is_some_and(|b| b.is_video()) => {
                let mut caption = f.label.clone();
                if let Some(bundle) = &f.archive {
                    let at = bundle
                        .files
                        .iter()
                        .zip(&bundle.selected)
                        .filter_map(|(frame, checked)| {
                            checked.then_some(frame.label.trim_start_matches("Кадр около "))
                        })
                        .collect::<Vec<_>>();
                    if !at.is_empty() {
                        caption = format!("Кадры ≈ {}", at.join(", "));
                    }
                }
                if !items.is_empty() {
                    caption.push_str(" · ");
                    caption.push_str(&items);
                }
                caption
            }
            Some(f) if items.is_empty() => f.label.clone(),
            Some(f) => format!("{} · {}", f.label, items),
            None => items,
        }
    }
    pub fn long_file(&self) -> Result<Option<crate::document::Document>, &'static str> {
        if self.text.len() <= 48000 {
            return Ok(None);
        }
        crate::document::Document::single(
            "Диктовка.txt",
            "text/plain",
            self.text.as_bytes().to_vec(),
        )
        .map(Some)
    }
    pub fn message(&self, current: &[Item]) -> Result<String, &'static str> {
        if self
            .file
            .as_ref()
            .and_then(|d| d.archive.as_ref())
            .is_some_and(|a| !a.selected.contains(&true))
        {
            return Err("Открой «Состав» и отметь данные для отправки.");
        }
        if self.text.trim().is_empty() {
            return Err("Напиши вопрос перед отправкой.");
        }
        let mut msg = if self.text.len() > 48000 {
            "Моё сообщение целиком находится в первом файле TXT. Прочитай его как мою реплику. Не пропускай конец. Если не можешь прочитать всё, сообщи об этом.".to_string()
        } else {
            self.text.trim().to_string()
        };
        for item in &self.items {
            if !current.contains(item) {
                return Err("Данные изменились. Открой вложения и выбери их снова.");
            }
            msg.push_str("\n\n");
            msg.push_str(&item.text);
        }
        if msg.len() > 48000 {
            return Err("Вопрос с вложениями больше 48 КБ. Сократи текст или убери вложение.");
        }
        Ok(msg)
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Turn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<crate::plan_memory::Memo>,
    pub question: String,
    pub caption: String,
    pub answer: String,
}
// Sealed serializes ciphertext as JSON bytes. Leave room for its envelope.
const BUDGET: usize = 60 * 1024;
const FORMAT: &str = "dayvector.conversation.v1";
#[cfg(test)]
pub fn snapshot(
    owner: &str,
    history: &[Turn],
    question: &str,
    caption: &str,
    answer: &str,
) -> Option<Vec<u8>> {
    snapshot_plan(owner, history, question, caption, answer, None)
}
pub fn snapshot_plan(
    owner: &str,
    history: &[Turn],
    question: &str,
    caption: &str,
    answer: &str,
    plan: Option<crate::plan_memory::Memo>,
) -> Option<Vec<u8>> {
    if owner.is_empty() {
        return None;
    }
    let answer = crate::proposal::visible_text(answer).trim();
    let plan_present = plan.is_some();
    let mut last = Turn {
        plan,
        question: if question.len() > 48000 {
            "[Длинное сообщение было передано файлом]".into()
        } else {
            question.to_owned()
        },
        caption: caption.to_owned(),
        answer: if answer.is_empty() && plan_present {
            "Предложение по плану.".into()
        } else if answer.is_empty() {
            "Было предложено изменение плана. Для проверки запроси его ещё раз.".into()
        } else {
            answer.into()
        },
    };
    let mut start = history.len().saturating_sub(19);
    loop {
        let turns: Vec<_> = history[start..]
            .iter()
            .chain(std::iter::once(&last))
            .collect();
        let bytes = serde_json::to_vec(&(FORMAT, owner, turns)).ok()?;
        if bytes.len() <= BUDGET {
            return Some(bytes);
        }
        if start < history.len() {
            start += 1;
            continue;
        }
        let field = [&mut last.answer, &mut last.question, &mut last.caption]
            .into_iter()
            .max_by_key(|s| s.len())?;
        if field.len() < 128 {
            if last.plan.take().is_some() {
                last.answer
                    .push_str("\n[План слишком велик для сохранения. Запроси его заново.]");
                continue;
            }
            return None;
        }
        let mut cut = field.len() * 3 / 4;
        while !field.is_char_boundary(cut) {
            cut -= 1;
        }
        field.truncate(cut);
        field.push_str("… [сокращено]");
    }
}
pub fn restore(owner: &str, bytes: &str) -> Option<Vec<Turn>> {
    if owner.is_empty() || bytes.len() > BUDGET {
        return None;
    }
    let (format, account, turns): (String, String, Vec<Turn>) = serde_json::from_str(bytes).ok()?;
    (format == FORMAT && account == owner && turns.len() <= 20).then_some(turns)
}
pub fn context(history: &[Turn]) -> Vec<(String, String)> {
    history[history.len().saturating_sub(4)..]
        .iter()
        .map(|t| {
            (
                if t.question.len() > 48000 {
                    "[Длинное сообщение было передано файлом]".into()
                } else {
                    t.question.clone()
                },
                t.plan.as_ref().map_or_else(
                    || t.answer.clone(),
                    |p| format!("{}\n\n{}", t.answer, p.context()),
                ),
            )
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    fn note() -> Item {
        Item {
            key: "n1".into(),
            targets: vec![],
            title: "Цель".into(),
            text: "Моя цель".into(),
        }
    }
    #[test]
    fn require_current_permission_and_content() {
        let draft = Draft {
            text: "Что дальше?".into(),
            items: vec![note()],
            file: None,
        };
        assert!(draft.message(&[]).is_err());
        let mut changed = note();
        changed.text.push('!');
        assert!(draft.message(&[changed]).is_err());
        assert_eq!(draft.message(&[note()]).unwrap(), "Что дальше?\n\nМоя цель");
        assert_eq!(draft.text, "Что дальше?");
    }
    #[test]
    fn limit_includes_all_attachments() {
        let mut draft = Draft {
            text: " ".into(),
            items: vec![note()],
            file: None,
        };
        assert!(draft.message(&[note()]).is_err());
        draft.text = "я".repeat(23999);
        assert!(draft.message(&[note()]).is_err());
    }
    #[test]
    fn full_long_draft_is_one_shot_text() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let text = "план на завтра ".repeat(15000) + "конец";
        let draft = Draft {
            text: text.clone(),
            ..Default::default()
        };
        let file = draft.long_file().unwrap().unwrap().content();
        let data = file["file_data"]
            .as_str()
            .unwrap()
            .split_once(',')
            .unwrap()
            .1;
        assert_eq!(STANDARD.decode(data).unwrap(), text.as_bytes());
        assert!(draft.message(&[]).unwrap().contains("TXT"));
        assert!(!context(&[Turn {
            plan: None,
            question: text,
            answer: "ok".into(),
            caption: "".into()
        }])[0]
            .0
            .contains("конец"));
    }
    #[test]
    fn history_is_owned_bounded_and_contains_only_visible_replies() {
        let mut history = Vec::new();
        for i in 0..23 {
            let data = snapshot(
                "a",
                &history,
                &i.to_string(),
                "file",
                "готово\n<dayvector>[{}]</dayvector>",
            )
            .unwrap();
            let text = std::str::from_utf8(&data).unwrap();
            assert!(!text.contains("<dayvector>"));
            assert!(restore("b", text).is_none() && restore("", text).is_none());
            history = restore("a", text).unwrap();
        }
        assert_eq!(history.len(), 20);
        assert_eq!(history[0].question, "3");
        assert_eq!(context(&history)[3].0, "22");
        assert!(restore("a", "bad").is_none());
        let bytes = snapshot("a", &history, &"х".repeat(30000), "", &"я".repeat(32000)).unwrap();
        assert!(bytes.len() <= BUDGET);
        let restored = restore("a", std::str::from_utf8(&bytes).unwrap()).unwrap();
        assert!(restored.last().unwrap().answer.ends_with("[сокращено]"));
        assert!(!restored.last().unwrap().question.contains('х'));
    }
    #[test]
    fn only_four_recent_pairs_without_attachments() {
        let turns: Vec<_> = (1..=7)
            .map(|i| Turn {
                plan: None,
                question: i.to_string(),
                caption: "Private".into(),
                answer: "Ok".into(),
            })
            .collect();
        assert_eq!(
            context(&turns),
            ["4", "5", "6", "7"].map(|n| (n.to_owned(), "Ok".into()))
        );
    }
}

/// Only suggest a source. Never attach a file or trigger an upload implicitly.
pub fn asks_for_source(text: &str) -> bool {
    let normalized = text.to_lowercase().replace('ё', "е");
    let s = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let has = |parts: &[&str]| parts.iter().any(|p| s.contains(p));
    if has(&[
        "без файла",
        "без базы",
        "не открывай",
        "не используй",
        "не проверяй",
        "не анализируй",
        "не переноси",
        "без вложен",
        "что такое",
        "как создать",
        "как открыть",
        "как сохранить",
        "без json",
        "without the file",
        "what is json",
        "how to",
        "базу знаний",
        "базы знаний",
        "базе знаний",
    ]) {
        return false;
    }
    let source = has(&[
        "json",
        "джейсон",
        "джейсан",
        "джей сан",
        "джей сон",
        "джсон",
        "джейзон",
        "sqlite",
        "zip",
        "зип",
        "базу",
        "из базы",
        "в базе",
        "моей базы",
        "выгрузк",
        "этот файл",
        "в файле",
        "из файла",
        "моем файле",
        "прикрепленн",
        "из архива",
        "в архиве",
        "database",
        "the file",
    ]);
    source
        && has(&[
            "посмотр",
            "провер",
            "прочита",
            "разбери",
            "разобрать",
            "проанализиру",
            "сверь",
            "покажи",
            "перенеси",
            "перенести",
            "импортируй",
            "загрузил",
            "прикрепил",
            "сохранил",
            "переписал",
            "скинул",
            "отправил",
            "нормально ли",
            "найди",
            "сколько",
            "какие задач",
            "что внутри",
            "открой",
            "достань",
            "извлеки",
            "что там",
            "check ",
            "read ",
            "analyze ",
            "import ",
            "look at ",
            "open ",
        ])
}

#[test]
fn file_suggestion_is_limited_to_requests_that_need_the_source() {
    for s in [
        "Так, я тебе файл в Джейсон переписал. А-а, базу целую. Посмотри. Там нормально всё вообще?",
        "Всё, что было в базе данных, все задачи перенести сюда.",
        "Сколько задач в файле?",
        "Проверь\n  последний JSON",
        "Check the JSON file",
    ] {assert!(asks_for_source(s),"{s}");}
    for s in [
        "Что такое JSON?",
        "Покажи план дня",
        "Как открыть JSON?",
        "Отправь без файла",
        "Проверь записи в базе знаний",
        "Напомни завтра о JSON",
        "Не используй базу, покажи текст",
        "Создай задачу обновить SQLite",
    ] {
        assert!(!asks_for_source(s), "{s}");
    }
}

pub fn shared_draft(text: &str) -> Result<&str, &'static str> {
    let text = text.trim();
    if text.is_empty() || text.contains('\0') {
        return Err("В сообщении нет подходящего текста.");
    }
    if text.len() > 48000 {
        return Err("Текст больше 48 КБ. Поделитесь коротким фрагментом.");
    }
    Ok(text)
}
#[test]
fn incoming_text_is_plain_and_bounded() {
    assert_eq!(
        shared_draft("  Перенеси на 10:30\n"),
        Ok("Перенеси на 10:30")
    );
    assert!(shared_draft("   ").is_err());
    assert!(shared_draft("A\0B").is_err());
    assert!(shared_draft(&"Ю".repeat(24001)).is_err());
}
