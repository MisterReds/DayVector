use planner_domain::{Command, Title};
use planner_local_store::{Store, StoreResult};
use rusqlite::{params, Connection};
use std::env;
use uuid::Uuid;

#[test]
fn edits_v1_task_and_preserves_identity_and_completion() -> StoreResult<()> {
    let id = Uuid::new_v4().to_string();
    let path = env::temp_dir().join(format!("planner-edit-{id}.sqlite3"));
    {
        let old = Connection::open(&path)?;
        old.execute_batch(include_str!("../src/schema.sql"))?;
        old.execute(
            "INSERT INTO tasks (id, title, done) VALUES (?1, ?2, 1)",
            params![id, "Старая задача"],
        )?;
    }
    let note = "К занятию:\n\n[Ссылка](https://example.org/video)";
    let edited = {
        let mut store = Store::open(&path)?;
        assert!(store.tasks()?[0].body_md.is_empty());
        let edited = store.apply(Command::Edit {
            id: id.clone(),
            title: Title::parse(" Новая задача ")?,
            body_md: note.into(),
        })?;
        assert!(store
            .apply(Command::Edit {
                id: "missing".into(),
                title: Title::parse("Не создавать задачу")?,
                body_md: String::new(),
            })
            .is_err());
        edited
    };
    assert_eq!(edited.len(), 1);
    assert_eq!(edited[0].id, id);
    assert_eq!(edited[0].title, "Новая задача");
    assert_eq!(edited[0].body_md, note);
    assert!(edited[0].done);
    assert_eq!(Store::open(&path)?.tasks()?, edited);
    std::fs::remove_file(path)?;
    Ok(())
}
