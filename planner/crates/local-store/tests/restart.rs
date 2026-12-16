use planner_domain::{Command, Title};
use planner_local_store::{Store, StoreResult};
use std::{env, path::Path, process};
use uuid::Uuid;

// The test executable starts a fresh process against its own temporary database.
#[test]
fn restart_round_trip() -> StoreResult<()> {
    const CHILD_DB: &str = "PLANNER_RESTART_TEST_DB";
    if let Some(path) = env::var_os(CHILD_DB) {
        let mut store = Store::open(Path::new(&path))?;
        let tasks = store.tasks()?;
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].title, "Подготовить смету");
        assert!(!tasks[0].done);
        for _ in 0..2 {
            store.apply(Command::SetDone {
                id: tasks[0].id.clone(),
                done: true,
            })?;
        }
        assert!(store
            .apply(Command::SetDone {
                id: "unknown".into(),
                done: true
            })
            .is_err());
        return Ok(());
    }

    let path = env::temp_dir().join(format!("planner-{}.sqlite3", Uuid::new_v4()));
    let mut expected =
        Store::open(&path)?.apply(Command::Add(Title::parse("  Подготовить смету  ")?))?;
    let status = process::Command::new(env::current_exe()?)
        .args(["--exact", "restart_round_trip"])
        .env(CHILD_DB, &path)
        .status()?;
    assert!(status.success());
    expected[0].done = true;
    assert_eq!(Store::open(&path)?.tasks()?, expected);
    std::fs::remove_file(path)?;
    Ok(())
}
