use planner_domain::{CardDraft, ChecklistDraft, TimeSpan, Title};
use planner_local_store::Store;

fn draft() -> CardDraft {
    CardDraft {
        id: None,
        title: Title::parse("Подготовить смету").unwrap(),
        body_md: "[Документы](https://example.org)".into(),
        done: false,
        deadline_utc: Some(550),
        block: Some(TimeSpan::new(1000, 3700).unwrap()),
        parent_id: None,
        checklist: vec![ChecklistDraft {
            id: None,
            title: Title::parse("Собрать цены").unwrap(),
            done: false,
        }],
    }
}

#[test]
fn one_save_moves_the_same_block_without_touching_the_deadline() {
    let file = std::env::temp_dir().join(format!("planner-card-{}.sqlite", uuid::Uuid::new_v4()));
    let mut store = Store::open(&file).unwrap();
    let first = store.save_card(draft()).unwrap();
    let mut update = draft();
    update.id = Some(first.task.id.clone());
    update.block = Some(TimeSpan::new(9100, 11800).unwrap());
    update.checklist[0].id = Some(first.checklist[0].id.clone());
    update.checklist[0].done = true;
    let second = store.save_card(update).unwrap();
    assert_eq!(first.block.unwrap().id, second.block.as_ref().unwrap().id);
    drop(store);
    let store = Store::open(&file).unwrap();
    assert_eq!(store.overdue(550).unwrap().len(), 0);
    assert_eq!(store.overdue(551).unwrap(), vec![second.task.clone()]);
    assert_eq!(store.task_plan(&second.task.id).unwrap(), second);
    drop(store);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn invalid_checklist_rolls_back_title_deadline_and_block() {
    let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let first = store.save_card(draft()).unwrap();
    let mut update = draft();
    update.id = Some(first.task.id.clone());
    update.title = Title::parse("Новое название").unwrap();
    update.deadline_utc = None;
    update.block = None;
    update.checklist[0].id = Some("not-owned-by-this-task".into());
    assert!(store.save_card(update).is_err());
    assert_eq!(first, store.task_plan(&first.task.id).unwrap());
}
