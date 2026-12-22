//! A single unread receipt, stored only under Android Keystore. Never replay commands.
use crate::proposal::visible_text;
#[cfg(target_os = "android")]
pub const FILE: &str = "assistant-reply.sealed";
// Versioned header also keeps the interrupted record above the sealed store minimum.
const HEADER: &str = "dayvector.reply.v1\n";
pub fn encode(owner: &str, answer: Option<&str>) -> String {
    let text = answer
        .map(|raw| visible_text(raw).trim())
        .map(|s| {
            if s.is_empty() {
                "Был предложен план. Запроси его заново для проверки. Задачи не изменены."
            } else {
                s
            }
        })
        .unwrap_or("");
    format!(
        "{HEADER}{}\n{text}",
        serde_json::to_string(owner).unwrap_or_default()
    )
}
pub fn decode<'a>(owner: &str, data: &'a str) -> Option<&'a str> {
    let (identity, answer) = data.strip_prefix(HEADER)?.split_once('\n')?;
    if owner.is_empty() || serde_json::from_str::<String>(identity).ok()? != owner {
        return None;
    }
    Some(if answer.is_empty() {
        "Запрос прервался. Данные повторно не отправлялись. Прикрепи нужные файлы и повтори вопрос."
    } else {
        answer
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unread_is_bound_to_account_and_contains_no_plan_commands() {
        let record = encode("alice", Some("Ответ\n<dayvector>[{}]</dayvector>"));
        assert_eq!(record, format!("{HEADER}\"alice\"\nОтвет"));
        assert_eq!(decode("alice", &record), Some("Ответ"));
        assert!(decode("bob", &record).is_none());
        assert!(decode("", &record).is_none());
    }
    #[test]
    fn interrupted_is_distinct_from_plan_only() {
        let interrupted = encode("a", None);
        assert!(interrupted.len() + 16 >= 30);
        assert!(decode("a", &interrupted).unwrap().contains("прервался"));
        let done = encode("a", Some("<dayvector>[]</dayvector>"));
        assert!(decode("a", &done).unwrap().contains("план"));
        assert!(decode("a", "invalid").is_none());
    }
}
