use planner_domain::{CardDraft, Title};
use planner_local_store::Store;
use std::{env, path::Path, process};
use uuid::Uuid;

fn draft(id: Option<String>, parent_id: Option<String>, title: &str) -> CardDraft {
    CardDraft {
        id,
        parent_id,
        title: Title::parse(title).unwrap(),
        body_md: String::new(),
        done: false,
        deadline_utc: None,
        block: None,
        checklist: Vec::new(),
    }
}

#[test]
fn subtasks_keep_identity_and_parent_across_process_restart() {
    const CHILD_DB: &str = "PLANNER_SUBTASK_RESTART_DB";
    if let Some(path) = env::var_os(CHILD_DB) {
        let store = Store::open(Path::new(&path)).unwrap();
        let parent = store.tasks().unwrap().into_iter().find(|task| task.parent_id.is_none()).unwrap();
        let child = store.tasks().unwrap().into_iter().find(|task| task.parent_id.is_some()).unwrap();
        assert_eq!(child.parent_id.as_deref(), Some(parent.id.as_str()));
        assert_eq!(child.id, env::var("PLANNER_SUBTASK_ID").unwrap());
        return;
    }

    let path = env::temp_dir().join(format!("planner-subtask-{}.sqlite", Uuid::new_v4()));
    let mut store = Store::open(&path).unwrap();
    let parent = store.save_card(draft(None, None, "Родитель")).unwrap();
    let child = store.save_card(draft(None, Some(parent.task.id.clone()), "Подзадача")).unwrap();
    let mut revised = draft(Some(child.task.id.clone()), child.task.parent_id.clone(), "Изменённая подзадача");
    revised.body_md = "Заметка сохранена".into();
    let saved = store.save_card(revised).unwrap();
    assert_eq!(saved.task.id, child.task.id);
    assert_eq!(saved.task.parent_id.as_deref(), Some(parent.task.id.as_str()));
    drop(store);

    let status = process::Command::new(env::current_exe().unwrap())
        .args(["--exact", "subtasks_keep_identity_and_parent_across_process_restart"])
        .env(CHILD_DB, &path)
        .env("PLANNER_SUBTASK_ID", &child.task.id)
        .status().unwrap();
    assert!(status.success());
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.task_plan(&child.task.id).unwrap().task, saved.task);
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn received_snapshot_is_exact_parent_scoped_and_survives_local_edit_and_reopen() {
    let path = env::temp_dir().join(format!("planner-received-plan-{}.sqlite", Uuid::new_v4()));
    let mut store = Store::open(&path).unwrap();
    let parent = store.save_card(draft(None, None, "Родитель")).unwrap();
    let child = store.save_card(draft(None, Some(parent.task.id.clone()), "Локальное имя")).unwrap();
    let snapshot = serde_json::json!({
        "title":"Имя на сервере",
        "deadline":{"kind":"date","date":"2026-12-14"},
        "time_blocks":[
            {"start_utc":"2026-12-14T01:00:00Z","end_utc":"2026-12-14T01:30:00Z","display_tzid":"Asia/Sakhalin"},
            {"start_utc":"2026-12-15T02:00:00Z","end_utc":"2026-12-15T02:30:00Z","display_tzid":"UTC"}
        ],
        "checklist":[{"title":"Готово","done":true},{"title":"Осталось","done":false}]
    });
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("INSERT INTO subtask_plan_checkpoint(task_id,parent_id,op_id,cursor,snapshot_json) VALUES(?1,?2,?3,'cursor',?4)",
        rusqlite::params![child.task.id, parent.task.id, Uuid::new_v4().to_string(), snapshot.to_string()]).unwrap();
    drop(db);

    store = Store::open(&path).unwrap();
    assert_eq!(store.received_subtask_snapshot(&child.task.id, &parent.task.id).unwrap(), Some(snapshot.clone()));
    let mut edit = draft(Some(child.task.id.clone()), Some(parent.task.id.clone()), "Локальная правка");
    edit.body_md = "Заметка локально".into();
    store.save_card(edit).unwrap();
    drop(store);

    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.task_plan(&child.task.id).unwrap().task.title, "Локальная правка");
    assert_eq!(reopened.task_plan(&child.task.id).unwrap().task.body_md, "Заметка локально");
    assert_eq!(reopened.received_subtask_snapshot(&child.task.id, &parent.task.id).unwrap(), Some(snapshot));
    assert_eq!(reopened.received_subtask_snapshot(&child.task.id, "different-parent").unwrap(), None);
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn rejects_parent_cycles() {
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let parent = store.save_card(draft(None, None, "Родитель")).unwrap();
    let child = store.save_card(draft(None, Some(parent.task.id.clone()), "Подзадача")).unwrap();
    let cyclic = draft(Some(parent.task.id.clone()), Some(child.task.id.clone()), "Родитель");
    assert!(store.save_card(cyclic).is_err());
    assert_eq!(store.task_plan(&parent.task.id).unwrap().task.parent_id, None);
}
