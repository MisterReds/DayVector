use planner_domain::{CardDraft, Title};
use planner_local_store::Store;
use rusqlite::Connection;
use std::{path::{Path, PathBuf}, fs};
use uuid::Uuid;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("planner-subtask-intent-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn db(&self) -> PathBuf { self.0.join("fixture.sqlite") }
}
impl Drop for Fixture {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn draft(parent_id: Option<String>, title: &str) -> CardDraft {
    CardDraft {
        id: None,
        parent_id,
        title: Title::parse(title).unwrap(),
        done: false,
        body_md: "[Материалы](https://example.invalid)".into(),
        deadline_utc: Some(1_797_000_000),
        block: None,
        checklist: vec![],
    }
}

fn intents(path: &Path) -> Vec<(String, String)> {
    let db = Connection::open(path).unwrap();
    let mut stmt = db.prepare("SELECT op_id,task_id FROM subtask_create_intents ORDER BY task_id").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
        .collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

#[test]
fn existing_and_new_subtasks_never_go_to_legacy_outbox() {
    let temp = Fixture::new();
    let path = temp.db();
    let mut store = Store::open(&path).unwrap();
    let root = store.save_card(draft(None,"Корень")).unwrap();
    let offline = store.save_card(draft(Some(root.task.id.clone()),"Локальная")).unwrap();
    assert!(intents(&path).is_empty());
    store.enable_sync().unwrap();
    // Create the root plus its deadline, not a root-shaped copy of the older child.
    assert_eq!(store.queued_sync_operations().unwrap(), 2);
    let child = store.save_card(draft(Some(root.task.id.clone()),"Синхронизируемая")).unwrap();
    let captured = intents(&path);
    assert_eq!(captured.len(), 2);
    assert!(captured.iter().all(|entry| Uuid::parse_str(&entry.0).is_ok()));
    assert!(captured.iter().any(|entry| entry.1 == child.task.id));
    assert!(captured.iter().any(|entry| entry.1 == offline.task.id));
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.task_plan(&child.task.id).unwrap(), child);
    assert_eq!(store.task_plan(&offline.task.id).unwrap(), offline);
    let mut edit = draft(Some(root.task.id.clone()), "Исправленный заголовок");
    edit.id = Some(child.task.id.clone());
    store.save_card(edit).unwrap();
    assert_eq!(store.queued_sync_operations().unwrap(), 2);
    assert_eq!(intents(&path), captured);
    let db = Connection::open(path).unwrap();
    let leaked: i64 = db.query_row(
        "SELECT count(*) FROM outbox WHERE task_id IN (?1,?2)",
        [&child.task.id,&offline.task.id],
        |r| r.get(0),
    ).unwrap();
    assert_eq!(leaked,0);
}

#[test]
fn old_database_upgrade_and_failed_intent_insertion_keep_legacy_state() {
    let temp = Fixture::new();
    let path = temp.db();
    let mut store = Store::open(&path).unwrap();
    store.enable_sync().unwrap();
    let root = store.save_card(draft(None,"Корень")).unwrap();
    drop(store);
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "DROP TABLE subtask_superseded; DROP TABLE subtask_decisions; DROP TABLE subtask_reviews; DROP TABLE subtask_local_edits; DROP TABLE subtask_edits; DROP TABLE subtask_update_receive; DROP TABLE local_mod_previous; DROP TABLE local_subtask_before_sync; DROP TABLE subtask_plan_checkpoint; DROP TABLE subtask_plan_receive; DROP TABLE subtask_receive; DROP TABLE subtask_create_dispatch; DROP TABLE subtask_create_intents; PRAGMA user_version=8;
         UPDATE replica SET generation='original-generation',cursor='original:5';
         UPDATE outbox SET state='acked', receipt_cursor='original:4' WHERE seq=1;
         INSERT INTO observed(op_id,cursor) VALUES('previous-operation','original:3');"
    ).unwrap();
    drop(db);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.task_plan(&root.task.id).unwrap(), root);
    assert!(intents(&path).is_empty());
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER injected_intent_failure BEFORE INSERT ON subtask_create_intents
         BEGIN SELECT RAISE(ABORT,'fixture failure'); END;"
    ).unwrap();
    assert!(store.save_card(draft(Some(root.task.id.clone()),"Не записано")).is_err());
    assert_eq!(store.tasks().unwrap(),vec![root.task.clone()]);
    assert!(intents(&path).is_empty());
    assert_eq!(db.query_row("SELECT cursor FROM replica",[],|r|r.get::<_,String>(0)).unwrap(),"original:5");
    assert_eq!(db.query_row("SELECT receipt_cursor FROM outbox WHERE seq=1",[],|r|r.get::<_,String>(0)).unwrap(),"original:4");
    assert_eq!(db.query_row("SELECT cursor FROM observed",[],|r|r.get::<_,String>(0)).unwrap(),"original:3");
}

#[test]
fn frozen_create_retries_exact_bytes_and_ack_keeps_later_local_edits() {
    let temp = Fixture::new();
    let path = temp.db();
    let mut store = Store::open(&path).unwrap();
    store.enable_sync().unwrap();
    let root = store.save_card(draft(None, "Корень")).unwrap();
    let child = store
        .save_card(draft(Some(root.task.id.clone()), "Подзадача"))
        .unwrap();
    let op = &intents(&path)[0].0;
    let db = Connection::open(&path).unwrap();
    // Start the test with a v9 database that already holds a queued intent and older sync state.
    db.execute_batch(
        "DROP TABLE subtask_superseded; DROP TABLE subtask_decisions; DROP TABLE subtask_reviews; DROP TABLE subtask_local_edits; DROP TABLE subtask_edits; DROP TABLE subtask_update_receive; DROP TABLE local_mod_previous; DROP TABLE local_subtask_before_sync; DROP TABLE subtask_plan_checkpoint; DROP TABLE subtask_plan_receive; DROP TABLE subtask_receive; DROP TABLE subtask_create_dispatch; PRAGMA user_version=9;
         UPDATE replica SET generation='original-generation',cursor='original:5';
         INSERT INTO observed(op_id,cursor) VALUES('old-op','original:4');",
    ).unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    let old_count = store.queued_sync_operations().unwrap();
    let scope = "test-replica/a";
    assert!(store.freeze_subtask_create(op, scope, |_| Err("encode failed".into())).is_err());
    let first = store
        .freeze_subtask_create(op, scope, |plan| {
            assert_eq!(plan, &child);
            Ok(format!("{}/{}/{}", plan.task.id, plan.task.parent_id.as_deref().unwrap(), plan.task.title).into_bytes())
        })
        .unwrap().unwrap();
    let mut edit = draft(Some(root.task.id.clone()), "Локальная правка");
    edit.id = Some(child.task.id.clone());
    let edited = store.save_card(edit).unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.freeze_subtask_create(op, scope, |_| panic!("retry re-encoded")).unwrap(), Some(first.clone()));
    assert!(store.freeze_subtask_create(op, "other", |_| panic!("changed scope")).is_err());
    assert!(store.complete_subtask_create(op, scope, b"different bytes", "h1:1").is_err());
    assert!(store.complete_subtask_create(op, scope, &first, "").is_err());
    assert_eq!(store.freeze_subtask_create(op, scope, |_| unreachable!()).unwrap(), Some(first.clone()));

    db.execute_batch("CREATE TRIGGER fail_ack BEFORE UPDATE OF receipt ON subtask_create_dispatch BEGIN SELECT RAISE(ABORT,'fixture failure'); END;").unwrap();
    assert!(store.complete_subtask_create(op, scope, &first, "h1:1").is_err());
    assert_eq!(store.freeze_subtask_create(op, scope, |_| unreachable!()).unwrap(), Some(first.clone()));
    db.execute_batch("DROP TRIGGER fail_ack").unwrap();
    store.complete_subtask_create(op, scope, &first, "h1:1").unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert!(store.freeze_subtask_create(op, scope, |_| unreachable!()).unwrap().is_none());
    store.complete_subtask_create(op, scope, &first, "h1:1").unwrap();
    assert!(store.complete_subtask_create(op, scope, &first, "h1:2").is_err());
    assert_eq!(store.task_plan(&child.task.id).unwrap(), edited);
    assert_eq!(store.queued_sync_operations().unwrap(), old_count);
    assert_eq!(db.query_row("SELECT cursor FROM replica", [], |r| r.get::<_, String>(0)).unwrap(), "original:5");
    assert_eq!(db.query_row("SELECT cursor FROM observed", [], |r| r.get::<_, String>(0)).unwrap(), "original:4");
}

#[test]
fn first_sync_enqueues_only_proven_local_children_of_roots_once() {
    let fixture = Fixture::new();
    let path = fixture.db();
    let mut store = Store::open(&path).unwrap();
    let root = store.save_card(draft(None, "Root")).unwrap();
    let child = store.save_card(draft(Some(root.task.id.clone()), "Offline")).unwrap();
    let deep = store.save_card(draft(Some(child.task.id.clone()), "Unsupported depth")).unwrap();
    let untracked = Uuid::new_v4().to_string();
    let db = Connection::open(&path).unwrap();
    db.execute("INSERT INTO tasks(id,title,body_md,done,parent_id) VALUES(?1,'Unknown provenance','',0,?2)",
        [&untracked, &root.task.id]).unwrap();
    assert!(intents(&path).is_empty());
    let mut edited = draft(Some(root.task.id.clone()), "Edited offline");
    edited.id = Some(child.task.id.clone());
    edited.done = true;
    store.save_card(edited).unwrap();
    store.enable_sync().unwrap();
    let captured = intents(&path);
    assert_eq!(captured.iter().map(|(_, id)| id).collect::<Vec<_>>(), [&child.task.id]);
    assert_ne!(child.task.id, deep.task.id);
    assert!(store.task_plan(&child.task.id).unwrap().task.done);
    drop(store);
    let mut store = Store::open(&path).unwrap();
    store.enable_sync().unwrap();
    assert_eq!(intents(&path), captured);
    let leaks:i64 = db.query_row("SELECT count(*) FROM outbox WHERE task_id!=?1", [&root.task.id], |r|r.get(0)).unwrap();
    assert_eq!(leaks,0);
}

#[test]
fn a_previous_replica_scope_is_not_reenrolled() {
    let fixture = Fixture::new();
    let path = fixture.db();
    let mut store = Store::open(&path).unwrap();
    let root = store.save_card(draft(None, "Root")).unwrap();
    let child = store.save_card(draft(Some(root.task.id), "Offline")).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute("UPDATE replica SET generation=?1,cursor='historic:8'",
        [Uuid::new_v4().to_string()]).unwrap();
    store.enable_sync().unwrap();
    assert!(intents(&path).is_empty());
    assert_eq!(store.task_plan(&child.task.id).unwrap(), child);
    let cursor: String = db.query_row("SELECT cursor FROM replica", [], |r|r.get(0)).unwrap();
    assert_eq!(cursor, "historic:8");
}

#[test]
fn first_enable_rolls_back_all_queue_changes_if_child_enqueue_fails() {
    let fixture = Fixture::new();
    let path = fixture.db();
    let mut store = Store::open(&path).unwrap();
    let root = store.save_card(draft(None, "Root")).unwrap();
    let child = store.save_card(draft(Some(root.task.id), "Offline")).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER reject_new_intent BEFORE INSERT ON subtask_create_intents
                      BEGIN SELECT RAISE(ABORT,'fixture reject'); END;").unwrap();
    assert!(store.enable_sync().is_err());
    assert!(!store.sync_enabled().unwrap());
    assert_eq!(store.queued_sync_operations().unwrap(), 0);
    assert_eq!(store.task_plan(&child.task.id).unwrap(), child);
    db.execute_batch("DROP TRIGGER reject_new_intent;").unwrap();
    store.enable_sync().unwrap();
    assert_eq!(intents(&path).len(), 1);
}
