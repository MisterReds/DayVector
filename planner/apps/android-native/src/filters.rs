use planner_local_store::{ListHit, ListTask};

// Search also includes completed and nested cards. A completed parent must
// never conceal a matching subtask.
pub fn matches(task: &ListTask, search: bool, archive: bool) -> bool {
    if search {
        task.hit.is_some()
    } else if archive {
        task.done
    } else {
        !task.done && task.parent_id.is_none()
    }
}

pub fn reason(hit: &ListHit) -> Option<String> {
    match hit {
        ListHit::Checklist { item, done } => {
            let mark = if *done { "✓ " } else { "" };
            Some(format!("Чек-лист · {mark}{item}"))
        }
        ListHit::Note(s) => Some(format!("Заметка · {s}")),
        ListHit::Label | ListHit::Title => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inbox_excludes_closed_and_nested_but_search_finds_both() {
        for (done, nested) in [(true, true), (false, true), (true, false), (false, false)] {
            let mut task = ListTask {
                id: "id".into(),
                title: "Название".into(),
                done,
                parent_id: nested.then(|| "parent".into()),
                labels: None,
                deadline: None,
                hit: None,
            };
            assert_eq!(matches(&task, false, false), !done && !nested);
            assert_eq!(matches(&task, false, true), done);
            assert!(!matches(&task, true, false));
            task.hit = Some(ListHit::Checklist {
                item: "Цены".into(),
                done,
            });
            assert!(matches(&task, true, false));
            assert_eq!(
                reason(task.hit.as_ref().unwrap()).unwrap(),
                if done {
                    "Чек-лист · ✓ Цены"
                } else {
                    "Чек-лист · Цены"
                }
            );
        }
        assert_eq!(
            reason(&ListHit::Note("смета".into())).as_deref(),
            Some("Заметка · смета")
        );
        assert_eq!(reason(&ListHit::Label), None);
        assert_eq!(reason(&ListHit::Title), None);
    }
}
