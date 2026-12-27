use planner_domain::{CardDraft, TimeSpan, Title};
use planner_local_store::{reminders::Edit, PlanningEdit, Store};
use std::path::Path;
fn task(when: Option<i64>) -> CardDraft {
    CardDraft {
        id: None,
        parent_id: None,
        title: Title::parse("Собрание").unwrap(),
        body_md: String::new(),
        done: false,
        block: None,
        deadline_utc: when,
        checklist: vec![],
    }
}
fn plan() -> PlanningEdit<'static> {
    PlanningEdit {
        expected: &[],
        additional: vec![],
        labels: Default::default(),
    }
}
const ON: Option<Edit> = Some(Edit {
    before: None,
    after: Some(10),
});
#[test]
fn reminder_restart_snooze_and_cancel() {
    let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let mut db = Store::open(&path).unwrap();
    let key = db
        .commit_series_with_reminder(task(Some(20000)), None, None, plan(), &[], ON)
        .unwrap()
        .task
        .id;
    assert_eq!(db.reminders(19000, None).unwrap().next, Some(19400));
    let events = db.reminders(19400, None).unwrap().ready;
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert!(e.deadline);
    assert_eq!(db.reminder_task(e.id).unwrap(), Some(key.clone()));
    assert_eq!(db.reminders(19401, None).unwrap().ready[0], *e);
    assert_eq!(db.acknowledge_reminders(&events, 19401).unwrap(), None);
    drop(db);
    let mut db = Store::open(&path).unwrap();
    assert!(db.reminders(19410, None).unwrap().ready.is_empty());
    let snooze = Some((e.id, e.due));
    let result = db.reminders(19420, snooze).unwrap();
    assert_eq!(result.cancel, vec![e.id]);
    assert_eq!(result.next, Some(20020));
    assert_eq!(db.reminders(19430, snooze).unwrap().next, Some(20020));
    let later = db.reminders(20020, None).unwrap().ready;
    assert_eq!(later.len(), 1);
    db.acknowledge_reminders(&later, 20020).unwrap();
    assert!(db.reminders(20030, snooze).unwrap().cancel.is_empty());
    db.trash_local(&key).unwrap();
    assert_eq!(db.reminders(20031, None).unwrap().cancel, vec![e.id]);
    assert!(db.reminder_task(e.id).unwrap().is_none());
    drop(db);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn series_uses_all_starts_and_recomputes_after_moves() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    let mut d = task(Some(40000));
    d.block = Some(TimeSpan::new(10000, 11000).unwrap());
    let mut p = plan();
    p.additional = vec![
        Some(TimeSpan::new(20000, 22000).unwrap()),
        Some(TimeSpan::new(30000, 30100).unwrap()),
    ];
    let saved = db
        .commit_series_with_reminder(d, None, None, p, &[false, true], ON)
        .unwrap();
    assert_eq!(db.tasks().unwrap().len(), 2);
    assert_eq!(db.reminders(1000, None).unwrap().next, Some(9400));
    db.move_block(
        &saved.block.unwrap().id,
        TimeSpan::new(25000, 26000).unwrap(),
    )
    .unwrap();
    assert_eq!(db.reminders(9400, None).unwrap().next, Some(19400));
    db.trash_local(&saved.task.id).unwrap();
    let s = db.reminders(20000, None).unwrap();
    assert!(s.ready.is_empty());
    assert_eq!(s.next, Some(29400));
    let s = db.reminders(29400, None).unwrap();
    assert_eq!(s.ready.len(), 1);
    assert!(!s.ready[0].deadline);
    assert!(db.reminders(40000, None).unwrap().ready.is_empty());
}
#[test]
fn missing_time_and_stale_rule_roll_back() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    db.put_draft("new", "{}").unwrap();
    assert!(db
        .commit_series_with_reminder(task(None), None, Some("new"), plan(), &[], ON)
        .is_err());
    assert!(db.tasks().unwrap().is_empty());
    assert!(db.draft("new").unwrap().is_some());
    let saved = db
        .commit_series_with_reminder(task(Some(5000)), None, None, plan(), &[], ON)
        .unwrap();
    let mut d = task(Some(6000));
    d.id = Some(saved.task.id.clone());
    assert!(db
        .commit_series_with_reminder(d, Some(&saved), None, plan(), &[], ON)
        .is_err());
    assert_eq!(db.task_plan(&saved.task.id).unwrap(), saved);
    let mut d = task(Some(5000));
    d.id = Some(saved.task.id.clone());
    d.done = true;
    db.save_card(d).unwrap();
    assert!(db.reminders(5000, None).unwrap().ready.is_empty());
}
