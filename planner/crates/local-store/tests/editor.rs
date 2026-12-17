use planner_domain::{CardDraft, Title};
use planner_local_store::Store;
use uuid::Uuid;

fn new(parent_id: Option<String>) -> CardDraft {
    CardDraft {
        id: None,
        parent_id,
        title: Title::parse("Смета").unwrap(),
        body_md: String::new(),
        done: false,
        deadline_utc: Some(1),
        block: None,
        checklist: vec![],
    }
}

#[test]
fn drafts_and_reversible_tree_survive_restart() {
    let path = std::env::temp_dir().join(format!("dv-{}.sqlite", Uuid::new_v4()));
    let mut db = Store::open(&path).unwrap();
    db.put_draft("new", r#"["черновик"]"#).unwrap();
    assert!(db.put_draft("new", "broken").is_err());
    assert!(db
        .commit_editor(new(Some("missing".into())), None, Some("new"))
        .is_err());
    drop(db);
    let mut db = Store::open(&path).unwrap();
    assert_eq!(db.draft("new").unwrap().as_deref(), Some(r#"["черновик"]"#));
    let root = db
        .commit_editor(new(None), None, Some("new"))
        .unwrap()
        .task
        .id;
    assert!(db.drafts().unwrap().is_empty());
    let child = db.save_card(new(Some(root.clone()))).unwrap().task.id;
    let leaf = db.save_card(new(Some(child.clone()))).unwrap().task.id;
    let export = db.export_portable().unwrap();
    assert!(db.trash_local("bad").is_err());
    db.trash_local(&leaf).unwrap();
    db.trash_local(&root).unwrap();
    drop(db);
    let db = Store::open(&path).unwrap();
    assert_eq!(db.hidden_tasks().unwrap().len(), 3);
    assert_eq!(db.trash_entries().unwrap().len(), 1);
    assert_eq!(db.export_portable().unwrap(), export);
    db.restore_local(&root).unwrap();
    assert_eq!(
        db.hidden_tasks().unwrap(),
        [leaf.clone()].into_iter().collect()
    );
    db.restore_local(&leaf).unwrap();
    assert!(db.hidden_tasks().unwrap().is_empty());
    assert_eq!(db.task_plan(&leaf).unwrap().task.parent_id, Some(child));
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn upgrade_v16_preserves_tasks_and_separates_local_edits() {
    let path = std::env::temp_dir().join(format!("dv-v16-{}.sqlite", Uuid::new_v4()));
    let mut db = Store::open(&path).unwrap();
    let root = db.save_card(new(None)).unwrap();
    drop(db);
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch("DROP VIEW hidden_tasks; DROP TABLE local_trash; DROP TABLE editor_drafts; PRAGMA user_version=16;").unwrap();
    drop(old);
    let mut db = Store::open(&path).unwrap();
    assert_eq!(db.task_plan(&root.task.id).unwrap(), root);
    db.enable_sync().unwrap();
    let queued = db.queued_sync_operations().unwrap();
    let exported = db.export_portable().unwrap();
    db.put_draft("edit:1", r#"["не отправлять"]"#).unwrap();
    db.move_draft_to_copy("edit:1").unwrap();
    let drafts = db.drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    assert!(drafts[0].0.starts_with("copy:"));
    db.trash_local(&root.task.id).unwrap();
    assert_eq!(db.queued_sync_operations().unwrap(), queued);
    assert_eq!(db.export_portable().unwrap(), exported);
    db.discard_draft(&drafts[0].0).unwrap();
    assert!(db.drafts().unwrap().is_empty());
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn completion_only_changes_status_and_survives_restart() {
    let path = std::env::temp_dir().join(format!("dv-complete-{}.sqlite", Uuid::new_v4()));
    let mut db = Store::open(&path).unwrap();
    let mut card = new(None);
    card.body_md = "Контакты".into();
    card.block = Some(planner_domain::TimeSpan::new(1800000000, 1800003600).unwrap());
    card.checklist.push(planner_domain::ChecklistDraft {
        id: None,
        title: Title::parse("Пункт").unwrap(),
        done: false,
    });
    let mut saved = db.save_card(card).unwrap();
    let id = saved.task.id.clone();
    db.enable_sync().unwrap();
    let queued = db.queued_sync_operations().unwrap();
    assert!(db.set_completed("missing", true).is_err());
    db.set_completed(&id, true).unwrap();
    db.set_completed(&id, true).unwrap();
    drop(db);
    let mut db = Store::open(&path).unwrap();
    saved.task.done = true;
    assert_eq!(db.task_plan(&id).unwrap(), saved);
    assert_eq!(db.queued_sync_operations().unwrap(), queued + 1);
    db.set_completed(&id, false).unwrap();
    saved.task.done = false;
    assert_eq!(db.task_plan(&id).unwrap(), saved);
    drop(db);
    std::fs::remove_file(path).unwrap();
}
