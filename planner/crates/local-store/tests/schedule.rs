use planner_domain::{Command, TimeSpan, Title};
use planner_local_store::{Store, StoreResult};
use std::env;
use uuid::Uuid;

#[test]
fn reschedule_is_durable_and_leaves_the_task_untouched() -> StoreResult<()> {
    let path = env::temp_dir().join(format!("planner-schedule-{}.sqlite3", Uuid::new_v4()));
    let (tasks, moved_id) = {
        let mut store = Store::open(&path)?;
        let tasks = store.apply(Command::Add(Title::parse("Занятие")?))?;
        let task_id = &tasks[0].id;
        // The first block crosses the window's start. The second touches only its end.
        let moved_id = store.schedule(task_id, TimeSpan::new(5, 15)?)?;
        store.schedule(task_id, TimeSpan::new(20, 25)?)?;
        let today = TimeSpan::new(10, 20)?;
        let blocks = store.blocks_between(today)?;
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id, moved_id);
        assert!(store.schedule("missing", TimeSpan::new(15, 20)?).is_err());
        assert!(store.move_block("missing", today).is_err());
        assert!(TimeSpan::new(20, 20).is_err());
        store.move_block(&moved_id, TimeSpan::new(21, 27)?)?;
        (tasks, moved_id)
    };
    let store = Store::open(&path)?;
    assert_eq!(store.tasks()?, tasks);
    assert!(store.blocks_between(TimeSpan::new(10, 20)?)?.is_empty());
    let tomorrow = store.blocks_between(TimeSpan::new(20, 30)?)?;
    assert_eq!(tomorrow.len(), 2);
    assert_eq!(tomorrow[1].id, moved_id);
    assert_eq!(tomorrow[1].span, TimeSpan::new(21, 27)?);
    drop(store);
    std::fs::remove_file(path)?;
    Ok(())
}
