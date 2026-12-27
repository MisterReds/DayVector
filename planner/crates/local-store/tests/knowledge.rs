use planner_domain::{Command, Title};
use planner_local_store::{EntryFilter::*, EntryText, PortableImport, Store};
use std::path::Path;
use uuid::Uuid;

fn note() -> EntryText {
    EntryText {
        kind: "rule".into(),
        title: "Среда".into(),
        body: "Планировать после 17:00\nТренировка".into(),
    }
}

#[test]
fn migration_reopen_and_old_backup() {
    let path = std::env::temp_dir().join(format!("knowledge-{}.sqlite", Uuid::new_v4()));
    let mut db = Store::open(&path).unwrap();
    db.apply(Command::Add(Title::parse("До обновления").unwrap()))
        .unwrap();
    let old = db.export_portable().unwrap();
    assert!(!String::from_utf8_lossy(&old).contains("knowledge"));
    drop(db);
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("DROP TABLE knowledge; PRAGMA user_version=18;")
        .unwrap();
    drop(raw);
    let mut db = Store::open(&path).unwrap();
    assert_eq!(db.tasks().unwrap()[0].title, "До обновления");
    let id = db.save_entry(None, &note(), false, false).unwrap();
    drop(db);
    let db = Store::open(&path).unwrap();
    assert_eq!(db.entry(&id).unwrap().content, note());
    assert_eq!(db.entries(Active, "ТРЕНи").unwrap().len(), 1);
    assert_eq!(db.entries(Active, "среда").unwrap().len(), 1);
    assert!(db.entries(Allowed, "").unwrap().is_empty());
    let mut fresh = Store::open(Path::new(":memory:")).unwrap();
    fresh
        .import_portable(&PortableImport::preview(&old).unwrap())
        .unwrap();
    assert_eq!(fresh.tasks().unwrap(), db.tasks().unwrap());
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn permissions_are_local_revocable_and_not_exported() {
    let mut db = Store::open(Path::new(":memory:")).unwrap();
    db.enable_sync().unwrap();
    let before = db.queued_sync_operations().unwrap();
    let id = db.save_entry(None, &note(), true, false).unwrap();
    let first = db.entry(&id).unwrap();
    assert_eq!(db.entries(Allowed, "").unwrap(), std::slice::from_ref(&first));
    db.save_entry(Some(&first), &note(), true, true).unwrap();
    assert!(db.entries(Allowed, "").unwrap().is_empty());
    assert!(db.save_entry(Some(&first), &note(), true, false).is_err());
    let archived = db.entry(&id).unwrap();
    assert!(archived.archived && !archived.allowed);
    db.save_entry(Some(&archived), &note(), true, false)
        .unwrap();
    assert!(!db.entry(&id).unwrap().allowed);
    db.save_entry(None, &note(), true, false).unwrap();
    db.save_entry(None, &note(), false, true).unwrap();
    assert_eq!(db.queued_sync_operations().unwrap(), before);
    let raw = db.export_portable().unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("allowed"));
    let preview = PortableImport::preview(&raw).unwrap();
    assert_eq!(preview.counts().knowledge, 3);
    let mut fresh = Store::open(Path::new(":memory:")).unwrap();
    fresh.import_portable(&preview).unwrap();
    assert_eq!(fresh.entries(Active, "").unwrap().len(), 2);
    assert_eq!(fresh.entries(Archive, "").unwrap().len(), 1);
    assert!(fresh.entries(Allowed, "").unwrap().is_empty());
    assert!(fresh.import_portable(&preview).is_err());
}

#[test]
fn failed_save_keeps_local_draft() {
    let path = std::env::temp_dir().join(format!("knowledge-{}.sqlite", Uuid::new_v4()));
    let mut db = Store::open(&path).unwrap();
    db.put_draft("knowledge:new", r#"{"title":"Draft"}"#)
        .unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail BEFORE DELETE ON editor_drafts BEGIN SELECT RAISE(ABORT,'test'); END;",
    )
    .unwrap();
    assert!(db.save_entry(None, &note(), false, false).is_err());
    assert!(db.entries(Active, "").unwrap().is_empty());
    assert!(db.draft("knowledge:new").unwrap().is_some());
    conn.execute_batch("DROP TRIGGER fail").unwrap();
    drop(conn);
    db.save_entry(None, &note(), false, false).unwrap();
    assert!(db.draft("knowledge:new").unwrap().is_none());
    let mut invalid = note();
    invalid.body = " ".into();
    assert!(db.save_entry(None, &invalid, true, false).is_err());
    drop(db);
    std::fs::remove_file(path).unwrap();
}
