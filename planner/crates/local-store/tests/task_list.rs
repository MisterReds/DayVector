use planner_domain::{CardDraft, ChecklistDraft, Title};
use planner_local_store::{Labels, ListHit, PlanningEdit, Store};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn fresh() -> Temp {
    Temp(std::env::temp_dir().join(format!("dayvector-list-{}.sqlite", uuid::Uuid::new_v4())))
}
fn task(name: &str, parent: Option<String>, done: bool) -> CardDraft {
    CardDraft {
        id: None,
        title: Title::parse(name).unwrap(),
        parent_id: parent,
        body_md: "Уточнить сумму".into(),
        done,
        block: None,
        deadline_utc: Some(1860000000),
        checklist: vec!["Цены на сырьё", "Цены на доставку"]
            .into_iter()
            .enumerate()
            .map(|(n, s)| ChecklistDraft {
                id: None,
                done: n == 0,
                title: Title::parse(s).unwrap(),
            })
            .collect(),
    }
}

#[test]
fn checklist_and_label_search_keeps_order_after_reopen_and_excludes_trashed_subtrees() {
    let tmp = fresh();
    let mut store = Store::open(&tmp.0).unwrap();
    let labels = Labels::parse("Бюджет", "план, #Поездка").unwrap();
    let id = store
        .commit_series(
            task("Подготовить смету", None, false),
            None,
            None,
            PlanningEdit {
                expected: &[],
                additional: vec![],
                labels: labels.clone(),
            },
            &[],
        )
        .unwrap()
        .task
        .id;
    let child = store
        .save_card(task("Сравнить цены", Some(id.clone()), true))
        .unwrap()
        .task
        .id;
    drop(store);

    let store = Store::open(&tmp.0).unwrap();
    assert_eq!(store.task_labels(&id).unwrap(), Some(labels));
    assert!(store.task_labels(&child).unwrap().is_none());
    let rows = store.list_tasks("  цЕНЫ ").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].deadline, Some(1860000000));
    assert_eq!(
        rows[0].hit,
        Some(ListHit::Checklist {
            item: "Цены на сырьё".to_owned(),
            done: true
        })
    );
    assert_eq!(rows[1].hit, Some(ListHit::Title));
    assert!(rows[1].done);
    assert_eq!(rows[1].parent_id.as_deref(), Some(id.as_str()));
    let parent = store.child_preview(&id).unwrap();
    assert_eq!(
        (parent.total, parent.done, parent.rows[0].0.as_str()),
        (1, 1, child.as_str())
    );
    assert_eq!(
        store.list_tasks("Доставку").unwrap()[0].hit,
        Some(ListHit::Checklist {
            item: "Цены на доставку".to_owned(),
            done: false
        })
    );
    for q in ["поездка", "#ПОЕЗДКА", "бюДЖЕТ"] {
        let rows = store.list_tasks(q).unwrap();
        assert_eq!(rows[0].hit, Some(ListHit::Label));
        assert!(rows[1].hit.is_none());
    }
    assert_eq!(
        store.list_tasks("уточНИТЬ").unwrap()[0].hit,
        Some(ListHit::Note("Уточнить сумму".into()))
    );
    assert_eq!(
        store
            .list_tasks("сырье")
            .unwrap()
            .iter()
            .filter(|r| r.hit.is_some())
            .count(),
        2
    );
    for q in ["#", "процент%", "_", "   ", "' OR 1=1"] {
        assert!(store.list_tasks(q).unwrap().iter().all(|t| t.hit.is_none()));
    }
    store.trash_local(&id).unwrap();
    assert!(store.list_tasks("Цены").unwrap().is_empty());
    assert_eq!(store.child_preview(&id).unwrap().total, 0);
    store.restore_local(&id).unwrap();
    store.trash_local(&child).unwrap();
    assert_eq!(store.child_preview(&id).unwrap().total, 0);
    assert_eq!(store.list_tasks("").unwrap().len(), 1);
}

#[test]
fn note_excerpt_is_bounded_and_keeps_original_text() {
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let mut draft = task("Письмо", None, false);
    draft.body_md = format!(
        "İ {}\n  Ёжик в тумане\n{}",
        "🦀".repeat(140),
        "текст ".repeat(120)
    );
    let original = draft.body_md.clone();
    let id = store.save_card(draft).unwrap().task.id;
    let row = store.list_tasks("ежик").unwrap().pop().unwrap();
    let Some(ListHit::Note(text)) = row.hit else {
        panic!("missing excerpt")
    };
    assert!(text.contains("Ёжик в тумане") && !text.contains('\n'));
    assert!(text.starts_with('…') && text.ends_with('…') && text.chars().count() <= 82);
    assert_eq!(store.task_plan(&id).unwrap().task.body_md, original);
}

#[test]
fn cropped_excerpt_trims_only_separators_preceding_the_match() {
    let mut store = Store::open(Path::new(":memory:")).unwrap();
    let mut draft = task("Лист", None, false);
    draft.body_md = format!("{}.{}Поиск: цель", "İ".repeat(100), " ".repeat(21));
    store.save_card(draft).unwrap();
    for (query, expected) in [
        ("поиск", "…Поиск: цель"),
        (": цель", "…Поиск: цель"),
        (".", "…İİİİİİİİİİİİİİİİİİİİİİ. Поиск: цель"),
    ] {
        let row = store.list_tasks(query).unwrap().pop().unwrap();
        assert_eq!(row.hit, Some(ListHit::Note(expected.into())));
    }
}

#[test]
fn projected_list_reaches_last_of_5201_and_limits_preview_not_counts() {
    let tmp = fresh();
    let store = Store::open(&tmp.0).unwrap();
    let db = rusqlite::Connection::open(&tmp.0).unwrap();
    db.execute_batch("
      WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5201)
      INSERT INTO tasks(id,title,body_md,done,parent_id)
      SELECT printf('t%d',i),printf('Дело %d',i),printf('%0512d',i),i%2=0,
        CASE WHEN i>1 AND i<=80 THEN 't1' END FROM n;
      INSERT INTO checklist_items(id,task_id,title,done,position)
      SELECT 'k'||id,id,CASE id WHEN 't5201' THEN 'Уникальный пункт' ELSE 'Сверить' END,0,0 FROM tasks;
    ").unwrap();
    let start = Instant::now();
    let basic = store.list_tasks("").unwrap();
    let plain = start.elapsed();
    assert_eq!(basic.len(), 5201);
    let start = Instant::now();
    let rows = store.list_tasks("УНИКАЛЬНЫЙ").unwrap();
    let searched = start.elapsed();
    let found = rows
        .iter()
        .filter(|r| r.hit.is_some())
        .map(|r| r.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(found, vec!["t5201"]);
    let start = Instant::now();
    let children = store.child_preview("t1").unwrap();
    let elapsed = start.elapsed();
    assert_eq!(
        (children.total, children.done, children.rows.len()),
        (79, 40, 40)
    );
    assert_eq!(children.rows[39].0, "t41");
    eprintln!("5201 tasks, 5201 checklist entries. List {plain:?}, search {searched:?}, children {elapsed:?}");
    // An invalid checklist cannot affect the normal list or silently give partial search results.
    db.execute(
        "UPDATE checklist_items SET title=CAST(x'80' AS TEXT) WHERE task_id='t5201'",
        [],
    )
    .unwrap();
    assert_eq!(store.list_tasks("").unwrap().len(), 5201);
    assert!(store.list_tasks("УНИКАЛЬНЫЙ").is_err());
}
