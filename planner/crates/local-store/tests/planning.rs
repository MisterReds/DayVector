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
