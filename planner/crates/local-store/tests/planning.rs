use planner_domain::{CardDraft, TimeSpan, Title};
use planner_local_store::{Labels, PlanningEdit, PortableImport, Store};
use std::path::Path;
fn card(id: Option<String>, start: i64) -> CardDraft {
    CardDraft {
        id,
        title: Title::parse("Смета").unwrap(),
        parent_id: None,
        deadline_utc: Some(1800000000),
        block: Some(TimeSpan::new(start, start + 3600).unwrap()),
        body_md: String::new(),
        done: false,
        checklist: vec![],
    }
}
#[test]
fn plan_move_export_and_sync() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    let at = 1797000000;
    let labels = Labels::parse("Ремонт", "Срочно, #срочно, Офис").unwrap();
    assert_eq!(labels.tags.len(), 2);
    let extra = TimeSpan::new(at + 86400, at + 90000).unwrap();
    let original = db
        .commit_planned(
            card(None, at),
            None,
            None,
            Some(PlanningEdit {
                expected: &[],
                additional: vec![Some(extra)],
                labels: labels.clone(),
            }),
        )
        .unwrap();
    let id = &original.task.id;
    let before = db.task_blocks(id).unwrap();
    assert_eq!(before.len(), 2);
    db.enable_sync().unwrap();
    assert_eq!(db.queued_sync_operations().unwrap(), 4);
    let moved = TimeSpan::new(at + 90000, at + 93600).unwrap();
    let edit = || PlanningEdit {
        expected: &before,
        additional: vec![Some(moved)],
        labels: labels.clone(),
    };
    let saved = db
        .commit_planned(
            card(Some(id.clone()), at),
            Some(&original),
            None,
            Some(edit()),
        )
        .unwrap();
    assert_eq!(db.queued_sync_operations().unwrap(), 5);
    assert_eq!(saved.deadline_utc, original.deadline_utc);
    assert!(db
        .commit_planned(
            card(Some(id.clone()), at),
            Some(&original),
            None,
            Some(edit())
        )
        .is_err());
    let after = db.task_blocks(id).unwrap();
    assert_eq!(after[0], before[0]);
    assert_eq!(after[1].id, before[1].id);
    assert_eq!(after[1].span, moved);
    let raw = db.export_portable().unwrap();
    let mut clean = Store::open(Path::new(":memory:")).unwrap();
    clean
        .import_portable(&PortableImport::preview(&raw).unwrap())
        .unwrap();
    assert_eq!(clean.labels().unwrap()[id], labels);
    assert_eq!(clean.task_blocks(id).unwrap(), after);
    let mut remove = card(Some(id.clone()), at);
    remove.block = None;
    db.commit_planned(
        remove,
        Some(&saved),
        None,
        Some(PlanningEdit {
            expected: &after,
            additional: vec![Some(moved)],
            labels,
        }),
    )
    .unwrap();
    assert_eq!(db.task_blocks(id).unwrap(), after[1..]);
    assert_eq!(db.queued_sync_operations().unwrap(), 6);
}

#[test]
fn series_survives_retry_restart_completion_and_export() {
    use planner_domain::ChecklistDraft;
    let path = std::env::temp_dir().join(format!("series-{}.sqlite", uuid::Uuid::new_v4()));
    let mut db = Store::open(&path).unwrap();
    db.enable_sync().unwrap();
    db.put_draft("new", "{}").unwrap();
    let db2 = rusqlite::Connection::open(&path).unwrap();
    db2.execute_batch("CREATE TRIGGER stop_second BEFORE INSERT ON tasks WHEN (SELECT count(*) FROM tasks)=1 BEGIN SELECT RAISE(ABORT,'test failure'); END;").unwrap();
    let at = 1797000000;
    let block = |n| Some(TimeSpan::new(at + n * 86400i64, at + n * 86400i64 + 3600).unwrap());
    let save = |db: &mut Store| {
        let mut draft = card(None, at);
        draft.body_md = "Заметка".into();
        draft.checklist.push(ChecklistDraft {
            id: None,
            title: Title::parse("Проверить").unwrap(),
            done: true,
        });
        db.commit_series(
            draft,
            None,
            Some("new"),
            PlanningEdit {
                expected: &[],
                additional: vec![block(1), None, block(3), block(4)],
                labels: Labels::parse("Спорт", "зал").unwrap(),
            },
            &[false, true, true, true],
        )
    };
    assert!(save(&mut db).is_err());
    assert!(db.tasks().unwrap().is_empty());
    assert_eq!(db.queued_sync_operations().unwrap(), 0);
    assert_eq!(db.draft("new").unwrap().as_deref(), Some("{}"));
    db2.execute_batch("DROP TRIGGER stop_second").unwrap();
    drop(db2);
    let original = save(&mut db).unwrap();
    assert!(db.draft("new").unwrap().is_none());
    assert_eq!(db.task_blocks(&original.task.id).unwrap().len(), 2);
    assert!(db.queued_sync_operations().unwrap() >= 3);
    drop(db);
    let mut db = Store::open(&path).unwrap();
    let tasks = db.tasks().unwrap();
    assert_eq!(tasks.len(), 3);
    let summary = db.schedule_summary().unwrap();
    let mut copies = tasks.iter().filter(|t| t.id != original.task.id);
    let first = &copies.next().unwrap().id;
    let other = &copies.next().unwrap().id;
    for id in [first, other] {
        let plan = db.task_plan(id).unwrap();
        assert_eq!(plan.task.body_md, "Заметка");
        assert_eq!(plan.deadline_utc, None);
        assert_ne!(plan.checklist[0].id, original.checklist[0].id);
        assert!(!plan.checklist[0].done);
        assert_eq!(db.labels().unwrap()[id].project, "Спорт");
        assert_eq!(summary[id].1, 1);
    }
    db.set_completed(first, true).unwrap();
    let raw = db.export_portable().unwrap();
    let mut clean = Store::open(Path::new(":memory:")).unwrap();
    clean
        .import_portable(&PortableImport::preview(&raw).unwrap())
        .unwrap();
    assert_eq!(summary, clean.schedule_summary().unwrap());
    assert!(clean.task_plan(first).unwrap().task.done);
    assert!(!clean.task_plan(other).unwrap().task.done);
    assert!(!clean.task_plan(&original.task.id).unwrap().task.done);
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn assistant_context_visibility_respects_day_and_note_permission() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    let day = TimeSpan::new(100, 200).unwrap();
    let later = TimeSpan::new(4000, 5000).unwrap();
    assert!(!db.has_chat_context(&[day]).unwrap());
    let saved = db
        .commit_planned(card(None, 150), None, None, None)
        .unwrap();
    assert!(db.has_chat_context(&[day]).unwrap());
    // A single scheduled block is selectable from any day, including the past.
    assert!(db.has_chat_context(&[later]).unwrap());
    db.schedule(&saved.task.id, TimeSpan::new(20, 80).unwrap())
        .unwrap();
    let tasks = db.chat_tasks().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].blocks, db.task_blocks(&saved.task.id).unwrap());
    assert_eq!(tasks[0].deadline, Some(1800000000));
    db.set_completed(&saved.task.id, true).unwrap();
    assert!(db.has_chat_context(&[day]).unwrap());
    assert!(!db.has_chat_context(&[later]).unwrap());
    db.trash_local(&saved.task.id).unwrap();
    assert!(db.chat_tasks().unwrap().is_empty());
    assert!(!db.has_chat_context(&[day]).unwrap());
    let note = planner_local_store::EntryText {
        title: "Title".into(),
        kind: "note".into(),
        body: "Body".into(),
    };
    db.save_entry(None, &note, false, false).unwrap();
    assert!(!db.has_chat_context(&[later]).unwrap());
    db.save_entry(None, &note, true, false).unwrap();
    assert!(db.has_chat_context(&[later]).unwrap());
}
