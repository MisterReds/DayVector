use dayvector_sync_client::SyncHalt;
use planner_domain::{CardDraft, Title};
use planner_local_store::{ConflictChoice, RecoveryState, Store};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

fn card(id: Option<String>, title: &str, note: &str) -> CardDraft {
    CardDraft {
        id,
        title: Title::parse(title).unwrap(),
        body_md: note.into(),
        done: false,
        deadline_utc: None,
        block: None,
        parent_id: None,
        checklist: Vec::new(),
    }
}

fn fixture() -> (std::path::PathBuf, Store, Connection, String, String) {
    let p = std::env::temp_dir().join(format!(
        "dayvector-conflict-{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let mut store = Store::open(&p).unwrap();
    let base = store
        .save_card(card(None, "Исходная", "Исходная заметка"))
        .unwrap();
    let id = base.task.id;
    store.enable_sync().unwrap();
    let peer = Connection::open(&p).unwrap();
    peer.execute("UPDATE outbox SET state='applied'", [])
        .unwrap();
    store
        .save_card(card(
            Some(id.clone()),
            "Локальная правка",
            "Исходная заметка",
        ))
        .unwrap();
    let server = json!({"id":id,"version":2,"title":"Правка сервера","body_md":"Заметка независимого клиента","status":"open","deadline":null,"time_blocks":[],"checklist":[]});
    peer.execute(
        "INSERT INTO cards VALUES (?1,2,?2)",
        params![id, server.to_string()],
    )
    .unwrap();
    let problem =
        json!({"code":"version_conflict","details":{"entity_type":"task","current":server}});
    peer.execute(
        "UPDATE outbox SET state='conflict',failure_json=?1 WHERE state='pending'",
        [problem.to_string()],
    )
    .unwrap();
    let op = peer
        .query_row("SELECT op_id FROM outbox WHERE state='conflict'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap();
    (p, store, peer, id, op)
}

#[test]
fn keep_my_edit_changes_only_its_fields_and_creates_a_fresh_operation() {
    let (p, mut store, peer, id, op) = fixture();
    let summary = store.sync_conflicts().unwrap();
    let preview = &summary.editable[0];
    assert_eq!(
        (preview.local_title.as_str(), preview.server_title.as_str()),
        ("Локальная правка", "Правка сервера")
    );
    store
        .resolve_sync_conflict(preview, ConflictChoice::KeepLocalEdit)
        .unwrap();
    let after = store.task_plan(&id).unwrap();
    assert_eq!(
        (after.task.title.as_str(), after.task.body_md.as_str()),
        ("Локальная правка", "Заметка независимого клиента")
    );
    let (new_op, raw) = peer
        .query_row(
            "SELECT op_id,request_json FROM outbox WHERE state='pending'",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .unwrap();
    assert_ne!(op, new_op);
    let action: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(action["action"]["expected_version"], 2);
    assert!(action["action"].get("body_md").is_none());
    assert_eq!(
        peer.query_row("SELECT state FROM outbox WHERE op_id=?1", [op], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "superseded"
    );
    drop(peer);
    drop(store);
    std::fs::remove_file(p).unwrap();
}
#[test]
fn stale_preview_can_not_silently_take_server_and_old_edit_stays_in_history() {
    let (p, mut store, peer, id, op) = fixture();
    let preview = store.sync_conflicts().unwrap().editable.remove(0);
    peer.execute("UPDATE cards SET version=3,snapshot_json=json_set(snapshot_json,'$.version',3,'$.title','Ещё новее')",[]).unwrap();
    assert!(store
        .resolve_sync_conflict(&preview, ConflictChoice::TakeServer)
        .is_err());
    assert_eq!(store.task_plan(&id).unwrap().task.title, "Локальная правка");
    let preview = store.sync_conflicts().unwrap().editable.remove(0);
    store
        .resolve_sync_conflict(&preview, ConflictChoice::TakeServer)
        .unwrap();
    assert_eq!(store.task_plan(&id).unwrap().task.title, "Ещё новее");
    assert_eq!(
        peer.query_row("SELECT state FROM outbox WHERE op_id=?1", [op], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "superseded"
    );
    assert_eq!(store.queued_sync_operations().unwrap(), 0);
    drop(peer);
    drop(store);
    std::fs::remove_file(p).unwrap();
}
#[test]
fn halt_survives_restart_without_deleting_local_draft_or_touching_queue() {
    let (p, mut store, peer, id, op) = fixture();
    let preview = store.sync_conflicts().unwrap().editable.remove(0);
    store.record_sync_halt(SyncHalt::HistoryChanged).unwrap();
    assert!(store
        .resolve_sync_conflict(&preview, ConflictChoice::TakeServer)
        .is_err());
    drop(store);
    let store = Store::open(&p).unwrap();
    assert_eq!(
        store.sync_recovery_state().unwrap(),
        Some(RecoveryState::HistoryChanged)
    );
    assert_eq!(store.task_plan(&id).unwrap().task.title, "Локальная правка");
    assert_eq!(
        peer.query_row("SELECT state FROM outbox WHERE op_id=?1", [op], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "conflict"
    );
    assert_eq!(store.queued_sync_operations().unwrap(), 1);
    drop(peer);
    drop(store);
    std::fs::remove_file(p).unwrap();
}
#[test]
fn unresolved_follow_up_is_never_discarded_for_a_single_conflict() {
    let (p, mut store, peer, id, _) = fixture();
    store
        .save_card(card(
            Some(id.clone()),
            "Другая локальная правка",
            "Исходная заметка",
        ))
        .unwrap();
    let summary = store.sync_conflicts().unwrap();
    assert!(summary.editable.is_empty());
    assert_eq!(summary.unsupported, 1);
    assert_eq!(store.queued_sync_operations().unwrap(), 2);
    assert_eq!(
        store.task_plan(&id).unwrap().task.title,
        "Другая локальная правка"
    );
    drop(peer);
    drop(store);
    std::fs::remove_file(p).unwrap();
}
