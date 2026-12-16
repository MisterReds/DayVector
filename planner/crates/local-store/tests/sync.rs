use dayvector_sync_client::Replica;
use planner_domain::{CardDraft, ChecklistDraft, TimeSpan, Title};
use planner_local_store::Store;
use rusqlite::{params, Connection};
use serde_json::json;

fn file() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "dayvector-embedded-test-{}.sqlite",
        uuid::Uuid::new_v4()
    ))
}

fn card(title: &str) -> CardDraft {
    CardDraft {
        id: None,
        title: Title::parse(title).unwrap(),
        body_md: "".into(),
        done: false,
        deadline_utc: None,
        block: None,
        parent_id: None,
        checklist: Vec::new(),
    }
}

#[test]
fn enrollment_and_offline_saves_use_the_same_database_and_transaction() {
    let path = file();
    let mut local = Store::open(&path).unwrap();
    let before = local.save_card(card("Локальная до связи")).unwrap();
    assert_eq!(local.queued_sync_operations().unwrap(), 0);
    local.enable_sync().unwrap();
    local.enable_sync().unwrap();
    assert_eq!(local.queued_sync_operations().unwrap(), 1);
    let mut attempt = card("Операция откатится");
    attempt.body_md = "x".repeat(40 * 1024);
    assert!(local.save_card(attempt).is_err());
    assert_eq!(local.tasks().unwrap(), vec![before.task]);
    assert_eq!(local.queued_sync_operations().unwrap(), 1);

    let mut next = card("Офлайн");
    next.deadline_utc = Some(1_773_200_400);
    next.block = Some(TimeSpan::new(1_773_204_000, 1_773_206_700).unwrap());
    next.checklist.push(ChecklistDraft {
        id: None,
        title: Title::parse("Пункт").unwrap(),
        done: true,
    });
    let saved = local.save_card(next).unwrap();
    assert_eq!(local.queued_sync_operations().unwrap(), 5);
    drop(local);
    let embedded = Replica::open_embedded(&path).unwrap();
    assert_eq!(
        embedded
            .outbox()
            .unwrap()
            .iter()
            .filter(|op| op.task_id == saved.task.id)
            .count(),
        4
    );
    drop(embedded);
    assert_eq!(
        Store::open(&path)
            .unwrap()
            .task_plan(&saved.task.id)
            .unwrap(),
        saved
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn projection_preserves_pending_local_intent_and_rejects_stale_open_editor() {
    let path = file();
    let mut local = Store::open(&path).unwrap();
    let initial = local.save_card(card("Изначально")).unwrap();
    local.enable_sync().unwrap();
    let backend = Connection::open(&path).unwrap();
    let id = &initial.task.id;
    let record = json!({"id":id,"version":7,"title":"С сервера","body_md":"","status":"open","deadline":null,
         "time_blocks":[],"checklist":[]});
    backend
        .execute(
            "INSERT INTO cards VALUES (?1,7,?2)",
            params![id, record.to_string()],
        )
        .unwrap();
    assert_eq!(local.project_sync().unwrap(), (0, 0));
    assert_eq!(local.task_plan(id).unwrap().task.title, "Изначально");
    backend
        .execute("UPDATE outbox SET state='applied' WHERE task_id=?1", [id])
        .unwrap();
    assert_eq!(local.project_sync().unwrap(), (1, 0));
    assert_eq!(local.task_plan(id).unwrap().task.title, "С сервера");
    let mut changed = card("Устаревшая правка");
    changed.id = Some(id.clone());
    assert!(local.save_card_checked(changed, Some(&initial)).is_err());
    assert_eq!(local.task_plan(id).unwrap().task.title, "С сервера");
    drop(backend);
    drop(local);
    std::fs::remove_file(path).unwrap();
}
