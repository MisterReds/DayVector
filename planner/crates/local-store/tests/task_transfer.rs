use planner_domain::{CardDraft, Title};
use planner_local_store::{
    sqlite_preview::{self, Snapshot},
    task_import::{is_transfer, Batch},
    Store,
};
use std::{path::Path, sync::atomic::AtomicBool};
fn db() -> Store {
    Store::open(Path::new(":memory:")).unwrap()
}
fn source(sql: &str) -> Snapshot {
    let folder = std::env::temp_dir();
    let path = folder.join(format!("dv-import-{}.sqlite", uuid::Uuid::new_v4()));
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(sql).unwrap();
    drop(c);
    let raw = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    sqlite_preview::inspect_reader(raw.as_slice(), raw.len(), &folder).unwrap()
}
const FIXTURE: &str = r#"
CREATE TABLE Tasks(task_id, title, description, parentTaskId, completedAt, dueDate, projectId, isDeleted, startTime, durationMinutes);
INSERT INTO Tasks VALUES
(2,'Подготовить билеты','Документы',1,1800000000,'2027-01-02T12:00:00+03:00',3,0,1800000000000,45),
(1,'Поездка','',NULL,NULL,'2027-01-03',3,0,NULL,NULL),
(3,'Не должно попасть','',NULL,NULL,NULL,NULL,1,NULL,NULL),
(4,'Цикл 1','',5,NULL,'неизвестно',4,0,NULL,NULL),
(5,'Цикл 2','',4,NULL,NULL,NULL,0,NULL,NULL),
(6,'Без родителя','',3,NULL,1800000000123,NULL,0,NULL,NULL),
(7,'','',NULL,NULL,NULL,NULL,0,NULL,NULL);
CREATE TABLE projects(id,title);
INSERT INTO projects VALUES (3,'Отдых'),(4,'');
CREATE TABLE tags(uuid,name);
INSERT INTO tags VALUES('u','лето'),('v','справки');
CREATE TABLE task_tags(task_id,tag_uuid);
INSERT INTO task_tags VALUES(2,'v'),(1,'u'),(1,'u');
CREATE TABLE task_history(name,done,deadline);
INSERT INTO task_history VALUES ('Чужой текст',0,1800000000);
"#;
fn read(snapshot: &Snapshot) -> Batch {
    Batch::prepare(
        &snapshot.tables.iter().collect::<Vec<_>>(),
        &AtomicBool::new(false),
    )
    .unwrap()
}
#[test]
fn real_sqlite_relationships_dates_history_and_group_undo() {
    let snap = source(FIXTURE);
    let batch = read(&snap);
    assert!(batch.preview.contains("Пропущено 2"));
    assert!(batch
        .preview
        .contains("Не удалось связать с родителем, сохраним отдельно — 3"));
    assert!(batch
        .preview
        .contains("Не распознано сроков или интервалов — 1"));
    assert!(batch.preview.contains("Не распознано проектов — 1"));
    let mut store = db();
    assert_eq!(batch.apply(&mut store).unwrap(), (5, 0));
    let all = store.tasks().unwrap();
    let task = |name: &str| all.iter().find(|r| r.title == name).unwrap();
    let child = task("Подготовить билеты");
    let parent = task("Поездка");
    assert!(child.done);
    assert_eq!(child.parent_id.as_ref(), Some(&parent.id));
    assert!(task("Цикл 1").parent_id.is_none() && task("Цикл 2").parent_id.is_none());
    assert_eq!(
        store.task_plan(&parent.id).unwrap().deadline_utc,
        Some(1799020740)
    );
    assert_eq!(
        store.task_plan(&child.id).unwrap().deadline_utc,
        Some(1798880400)
    );
    assert_eq!(
        store
            .task_plan(&task("Без родителя").id)
            .unwrap()
            .deadline_utc,
        Some(1800000000)
    );
    let block = store.task_plan(&child.id).unwrap().block.unwrap();
    assert_eq!(block.span.start_utc(), 1800000000);
    assert_eq!(block.span.end_utc(), 1800002700);
    assert_eq!(store.reminder(&child.id).unwrap(), None);
    assert_eq!(store.labels().unwrap()[&parent.id].project, "Отдых");
    assert_eq!(store.labels().unwrap()[&parent.id].tags, ["лето"]);
    assert_eq!(store.labels().unwrap()[&child.id].tags, ["справки"]);
    let receipt = store.recent_imports().unwrap().pop().unwrap();
    assert_eq!(
        (receipt.added, receipt.skipped, receipt.existing),
        (5, 2, 0)
    );
    store.set_import_trash(&receipt).unwrap();
    assert_eq!(store.hidden_tasks().unwrap().len(), 5);
    assert_eq!(batch.apply(&mut store).unwrap(), (0, 5));
    assert!(store.set_import_trash(&receipt).is_err());
    store
        .set_import_trash(&store.recent_imports().unwrap()[0])
        .unwrap();
    assert!(store.hidden_tasks().unwrap().is_empty());
    store.set_completed(&child.id, false).unwrap();
    assert!(store.set_import_trash(&receipt).is_err());
    assert!(store.hidden_tasks().unwrap().is_empty());
}
fn add(name: &str, parent: Option<String>) -> CardDraft {
    CardDraft {
        id: None,
        title: Title::parse(name).unwrap(),
        parent_id: parent,
        done: false,
        body_md: String::new(),
        deadline_utc: None,
        block: None,
        checklist: Vec::new(),
    }
}
#[test]
fn group_undo_protects_existing_tasks_new_children_drafts_and_subsequent_edits() {
    let mut db = db();
    let existing = db.save_card(add("Поездка", None)).unwrap().task;
    let batch = read(&source(FIXTURE));
    assert_eq!(batch.apply(&mut db).unwrap(), (4, 1));
    let receipt = db.recent_imports().unwrap().pop().unwrap();
    assert_eq!(batch.receipt(&db).unwrap(), Some(receipt.clone()));
    let members = db.imported_ids(receipt.id).unwrap();
    assert_eq!(members.len(), 4);
    assert!(!members.contains(&existing.id));
    db.set_import_trash(&receipt).unwrap();
    assert!(db.import_receipt(receipt.id).unwrap().unwrap().in_trash);
    assert!(!db.hidden_tasks().unwrap().contains(&existing.id));
    db.set_import_trash(&db.recent_imports().unwrap()[0])
        .unwrap();
    let task = db
        .tasks()
        .unwrap()
        .into_iter()
        .find(|t| t.title == "Цикл 1")
        .unwrap();
    let key = format!("edit:{}", task.id);
    db.put_draft(&key, "{}").unwrap();
    assert!(db.set_import_trash(&receipt).is_err());
    db.discard_draft(&key).unwrap();
    let child = db
        .save_card(add("Добавлено вручную", Some(task.id.clone())))
        .unwrap();
    assert!(db.set_import_trash(&receipt).is_err());
    assert!(!db.hidden_tasks().unwrap().contains(&child.task.id));
    let mut updated = add("После правки", None);
    updated.id = Some(task.id.clone());
    db.save_card(updated).unwrap();
    assert_eq!(batch.apply(&mut db).unwrap(), (0, 5));
    assert_eq!(db.tasks().unwrap().len(), 6);
}
#[test]
fn never_join_project_ids_across_unrelated_databases_and_reject_ambiguous_or_cancelled() {
    let a =
        source("CREATE TABLE tasks(id,title,project_id);INSERT INTO tasks VALUES(1,'Визит',4);");
    let b =
        source("CREATE TABLE projects(id,title);INSERT INTO projects VALUES(4,'Чужой проект');");
    let mut db = db();
    let batch = Batch::prepare(&[&a.tables[0], &b.tables[0]], &AtomicBool::new(false)).unwrap();
    batch.apply(&mut db).unwrap();
    assert!(db.labels().unwrap().is_empty());
    assert!(Batch::prepare(&[&a.tables[0], &a.tables[0]], &AtomicBool::new(false)).is_err());
    assert!(Batch::prepare(&[&a.tables[0]], &AtomicBool::new(true)).is_err());
}
#[test]
fn transfer_intent_does_not_intercept_rescheduling_or_a_question() {
    for command in [
        "Перенеси все задачи из базы в DayVector",
        "Перенеси всё из этой базы",
        "Импортируй БД",
        "Перенеси всю базу сюда",
        "Всё из JSON перенеси в приложение",
        "Перенеси сюда всё, что было в базе данных",
    ] {
        assert!(is_transfer(command), "{command}");
    }
    assert!(is_transfer(
        "Всё, что было в базе данных, все задачи перенести сюда."
    ));
    for text in [
        "Не импортируй задачи из базы",
        "Как перенести задачи?",
        "Не удалось перенести задачи из файла",
        "Покажи перенесённые дела в DayVector",
        "Сколько задач можно перенести из базы",
        "Перенеси задачи из базы и распланируй день",
        "Загрузи все из JSON и составь расписание",
        "Перенеси задачи на завтра",
        "Перенеси задачи из этой базы на завтра",
        "Сколько задач можно перенести сюда?",
        "Перенеси только задачи проекта Дом из базы",
    ] {
        assert!(!is_transfer(text), "{text}");
    }
}
#[test]
fn large_transfer_reopen_undo_and_repeat() {
    let source=source("CREATE TABLE tasks(id,title,isDone,deadline,description); WITH RECURSIVE x(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM x WHERE i<5201) INSERT INTO tasks SELECT i,'Дело '||i, i%2, 1800000000+i*60,'Заметка' FROM x;");
    let path = std::env::temp_dir().join(format!("dv-task-{}.db", uuid::Uuid::new_v4()));
    let mut db = Store::open(&path).unwrap();
    let now = std::time::Instant::now();
    let batch = read(&source);
    let preview = now.elapsed();
    assert_eq!(batch.apply(&mut db).unwrap(), (5201, 0));
    let applied = now.elapsed() - preview;
    drop(db);
    let mut db = Store::open(&path).unwrap();
    let r = db.recent_imports().unwrap().pop().unwrap();
    let now = std::time::Instant::now();
    db.set_import_trash(&r).unwrap();
    let undo = now.elapsed();
    assert_eq!(db.hidden_tasks().unwrap().len(), 5201);
    db.set_import_trash(&db.recent_imports().unwrap()[0])
        .unwrap();
    assert!(db.hidden_tasks().unwrap().is_empty());
    assert_eq!(batch.apply(&mut db).unwrap(), (0, 5201));
    assert_eq!(db.tasks().unwrap().len(), 5201);
    eprintln!("5201 tasks. Preview {preview:?}, commit {applied:?}, recycle {undo:?}");
    drop(db);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn compare_rejects_changed_matches_and_receipts_guard_the_same_input() {
    let s = source(FIXTURE);
    let mut db = db();
    let pending = read(&s).compare(&db).unwrap();
    assert_eq!(pending.to_add(), 5);
    db.save_card(add("Поездка", None)).unwrap();
    assert!(pending.apply(&mut db).is_err());
    assert_eq!(db.tasks().unwrap().len(), 1);
    let ready = read(&s).compare(&db).unwrap();
    assert_eq!(ready.to_add(), 4);
    assert_eq!(ready.apply(&mut db).unwrap(), (4, 1));
    let repeated = read(&s).compare(&db).unwrap();
    assert_eq!(repeated.to_add(), 0);
    assert_eq!(repeated.apply(&mut db).unwrap(), (0, 5));
}

#[test]
fn foreign_keys_stay_private_and_completed_at_must_be_plausible() {
    let data = source(
        r#"
    CREATE TABLE todo_entity(id,title,projectId,completedAt,dueDate);
    INSERT INTO todo_entity VALUES (1,'Без имени','unrelated-code','false',20270103),
        (2,'С проектом','known','2026-12-01',NULL),
        (3,'Непонятный флаг','removed','-1',NULL);
    CREATE TABLE projects(id,title,isDeleted,deletedAt);
    INSERT INTO projects VALUES('known','Работа',0,NULL),('removed','Не брать',0,1800000000);
    CREATE TABLE tag(id,name);
    INSERT INTO tag VALUES(5,'Нужное');
    CREATE TABLE task_tag(task,tag,isDeleted,deletedAt);
    INSERT INTO task_tag VALUES(2,5,0,1800000000);
    "#,
    );
    let b = read(&data);
    assert!(b.preview.contains("Не распознано проектов — 2"));
    assert!(b.preview.contains("Неизвестный статус"));
    let mut s = db();
    b.apply(&mut s).unwrap();
    let tasks = s.tasks().unwrap();
    let labels = s.labels().unwrap();
    assert_eq!(labels.len(), 1);
    let visible = tasks.iter().find(|t| t.done).unwrap();
    assert_eq!(visible.title, "С проектом");
    assert_eq!(labels[&visible.id].project, "Работа");
    assert!(labels[&visible.id].tags.is_empty());
    let t = tasks.iter().find(|t| t.title == "Без имени").unwrap();
    assert_eq!(s.task_plan(&t.id).unwrap().deadline_utc, Some(1799020740));
    assert!(!t.done);
    let named =
        source("CREATE TABLE task(title,project); INSERT INTO task VALUES('Дело','Студия');");
    read(&named).apply(&mut s).unwrap();
    assert!(s.labels().unwrap().values().any(|l| l.project == "Студия"));
}

#[test]
fn small_day_gets_only_recent_misses_but_the_counter_includes_the_full_day() {
    use planner_domain::TimeSpan;
    let span = TimeSpan::new(2000, 3000).unwrap();
    let mut db = db();
    let mut ids = vec![];
    for at in 0..8 {
        let mut task = add(&format!("Встреча {at}"), None);
        task.body_md = "Очень длинное описание".repeat(500);
        task.deadline_utc = Some(2100 + at);
        task.block = (at >= 6).then(|| TimeSpan::new(1990, 2222).unwrap());
        task.done = at == 7;
        ids.push(db.save_card(task).unwrap().task.id);
    }
    db.schedule(&ids[7], TimeSpan::new(2400, 2500).unwrap())
        .unwrap();
    assert_eq!(db.done_in_window(span).unwrap(), 1);
    assert_eq!(
        db.agenda_line(&ids[6]).unwrap().unwrap().deadline,
        Some(2106)
    );
    let (count, preview) = db.missed_summary(2250, span).unwrap();
    assert_eq!(count, 7);
    assert_eq!(
        preview.iter().map(|r| r.1).collect::<Vec<_>>(),
        [2105, 2104, 2103, 2102]
    );
    assert!(db.missed_summary(2100, span).unwrap().1.is_empty());
    assert_eq!(db.deadlines(span).unwrap().len(), 7);
}

#[test]
fn txt_merges_into_a_populated_store_and_undo_never_touch_existing_entries() {
    use planner_local_store::PortableImport;
    let list = PortableImport::preview_lines(
        "Поездка\r\n\r\nПроверить маршрут\r\nВыход в 07:15".as_bytes(),
    )
    .unwrap();
    let mut store = db();
    assert!(store.can_restore_portable().unwrap());
    let existing = store.save_card(add("Поездка", None)).unwrap().task;
    assert!(!store.can_restore_portable().unwrap());
    let import = Batch::from_list(&list).unwrap().compare(&store).unwrap();
    assert_eq!(import.to_add(), 2);
    assert_eq!(store.tasks().unwrap().len(), 1);
    assert_eq!(import.apply(&mut store).unwrap(), (2, 1));
    let a = import.receipt(&store).unwrap().unwrap();
    assert_eq!((a.skipped, a.existing), (1, 1));
    let copy =
        PortableImport::preview_lines("Поездка\nПроверить маршрут\nВыход в 07:15\n".as_bytes())
            .unwrap();
    let again = Batch::from_list(&copy).unwrap().compare(&store).unwrap();
    assert_eq!(again.to_add(), 0);
    assert_eq!(a, again.receipt(&store).unwrap().unwrap());
    store.set_import_trash(&a).unwrap();
    assert_eq!(store.hidden_tasks().unwrap().len(), 2);
    assert!(store.tasks().unwrap().iter().any(|t| t.id == existing.id));
}

#[test]
fn old_imports_reopen_by_content_beyond_the_first_two_pages() {
    use planner_local_store::{task_import::RECEIPTS_PER_PAGE, PortableImport};
    let path = std::env::temp_dir().join(format!("dv-history-{}.sqlite", uuid::Uuid::new_v4()));
    let list = |n: usize| {
        let text = format!("Тестовый пункт {n}");
        Batch::from_list(&PortableImport::preview_lines(text.as_bytes()).unwrap()).unwrap()
    };
    let total = 2 * RECEIPTS_PER_PAGE + 1;
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.import_count().unwrap(), 0);
    for i in 0..total {
        assert_eq!(list(i).apply(&mut store).unwrap(), (1, 0));
    }
    let original = list(0).receipt(&store).unwrap().unwrap();
    store.set_import_trash(&original).unwrap();
    drop(store);

    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.import_count().unwrap(), total);
    let mut rows = store.recent_imports().unwrap();
    assert_eq!(rows.len(), RECEIPTS_PER_PAGE);
    rows.extend(store.imports_from(RECEIPTS_PER_PAGE).unwrap());
    assert_eq!(rows.len(), total - 1);
    rows.extend(store.imports_from(2 * RECEIPTS_PER_PAGE).unwrap());
    assert_eq!(rows.len(), total);
    assert!(rows.windows(2).all(|pair| pair[0].id > pair[1].id));
    assert!(store.imports_from(total).unwrap().is_empty());
    let old = list(0).compare(&store).unwrap();
    assert_eq!(old.to_add(), 0);
    assert_eq!(old.previous_import(), rows.last());
    let receipt = old.previous_import().unwrap();
    assert_eq!(receipt.id, original.id);
    assert!(receipt.in_trash && old.preview.contains("в корзине"));
    assert_eq!(old.apply(&mut store).unwrap(), (0, 1));
    assert_eq!(store.hidden_tasks().unwrap().len(), 1);
    store.set_import_trash(receipt).unwrap();
    assert!(store.hidden_tasks().unwrap().is_empty());
    assert!(store.set_import_trash(receipt).is_err());
    assert_eq!(
        list(0).compare(&store).unwrap().previous_import(),
        Some(&original)
    );
    assert_eq!(store.import_count().unwrap(), total);
    drop(store);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn duplicate_task_titles_do_not_link_to_an_unrelated_import() {
    use planner_local_store::PortableImport;
    let mut store = db();
    let list =
        |s: &str| Batch::from_list(&PortableImport::preview_lines(s.as_bytes()).unwrap()).unwrap();
    list("Поездка\nДокументы").apply(&mut store).unwrap();
    let single = list("Поездка").compare(&store).unwrap();
    assert_eq!(single.to_add(), 0);
    assert!(single.previous_import().is_none());
    assert!(single.receipt(&store).unwrap().is_none());
    assert_eq!(store.import_count().unwrap(), 1);
}

const BACKUP_PASS: &str = "Длинная тестовая фраза";
const WHEN: i64 = 1_800_000_000;

#[test]
fn full_backup_reopens_large_trashed_import_and_preserves_membership() {
    let snap = source(
        "CREATE TABLE Tasks(id,title,parentTaskId,isDone,deadline,projectId);
         WITH RECURSIVE x(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM x WHERE i<5201)
         INSERT INTO Tasks SELECT i,'Задача '||i,CASE WHEN i%5=0 THEN i-1 END,
            i%2,1800000000+i*60,3 FROM x;
         CREATE TABLE projects(id,title);
         INSERT INTO projects VALUES(3,'Проверка');",
    );
    let batch = read(&snap);
    let mut origin = db();
    assert_eq!(batch.apply(&mut origin).unwrap(), (5201, 0));
    let live = batch.receipt(&origin).unwrap().unwrap();
    origin.set_import_trash(&live).unwrap();
    let trashed = batch.receipt(&origin).unwrap().unwrap();
    assert!(trashed.in_trash);
    let old_members = origin.imported_ids(live.id).unwrap();
    assert_eq!(old_members.len(), 5201);
    let bytes = origin.export_vault(BACKUP_PASS, WHEN, true).unwrap();
    let path = std::env::temp_dir().join(format!("dv-transfer-{}.db", uuid::Uuid::new_v4()));
    let mut target = Store::open(&path).unwrap();
    let review = target.preview_vault(bytes, BACKUP_PASS, false).unwrap();
    let r = review.report();
    assert_eq!((r.tasks, r.imports, r.trash), (5201, 1, 5201));
    assert!(r.examples.iter().all(|e| e.starts_with("В корзине")));
    assert_eq!(target.import_count().unwrap(), 0);
    target.apply_vault(&review, &[]).unwrap();
    drop(target);
    let mut target = Store::open(&path).unwrap();
    assert_eq!(old_members, target.imported_ids(live.id).unwrap());
    assert_eq!(target.hidden_tasks().unwrap(), old_members);
    assert_eq!(batch.receipt(&target).unwrap(), Some(trashed.clone()));
    assert_eq!(batch.apply(&mut target).unwrap(), (0, 5201));
    assert!(target.set_import_trash(&live).is_err());
    target.set_import_trash(&trashed).unwrap();
    assert!(target.hidden_tasks().unwrap().is_empty());
    assert_eq!(batch.receipt(&target).unwrap(), Some(live.clone()));
    target.set_import_trash(&live).unwrap();
    assert_eq!(target.hidden_tasks().unwrap(), old_members);
    drop(target);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn backup_retains_the_original_edit_guard_and_txt_replay_without_leaking_to_merge() {
    let mut origin = db();
    let txt =
        planner_local_store::PortableImport::preview_lines("Поездка\nПочта".as_bytes()).unwrap();
    let batch = Batch::from_list(&txt).unwrap();
    let existing = origin.save_card(add("Поездка", None)).unwrap().task;
    assert_eq!(batch.apply(&mut origin).unwrap(), (1, 1));
    let receipt = batch.receipt(&origin).unwrap().unwrap();
    assert!(!origin
        .imported_ids(receipt.id)
        .unwrap()
        .contains(&existing.id));
    let mut change = add("Почта после изменения", None);
    change.id = origin.imported_ids(receipt.id).unwrap().into_iter().next();
    origin.save_card(change).unwrap();
    let full = origin.export_vault(BACKUP_PASS, WHEN, true).unwrap();
    let exchange = origin.export_vault(BACKUP_PASS, WHEN, false).unwrap();
    for (copy, merge) in [(exchange, false), (full.clone(), true)] {
        let mut target = db();
        let review = target.preview_vault(copy, BACKUP_PASS, merge).unwrap();
        assert_eq!(review.report().imports, 0);
        target.apply_vault(&review, &[]).unwrap();
        assert_eq!(target.tasks().unwrap().len(), 2);
        assert_eq!(target.import_count().unwrap(), 0);
    }
    let mut target = db();
    let review = target.preview_vault(full, BACKUP_PASS, false).unwrap();
    target.apply_vault(&review, &[]).unwrap();
    assert_eq!(
        target.recent_imports().unwrap(),
        std::slice::from_ref(&receipt)
    );
    assert!(target.set_import_trash(&receipt).is_err());
    assert!(target.hidden_tasks().unwrap().is_empty());
    assert_eq!(batch.apply(&mut target).unwrap(), (0, 2));
    assert_eq!(target.tasks().unwrap().len(), 2);
}

#[test]
fn backup_receipts_restore_atomically_even_if_a_member_write_fails() {
    let mut origin = db();
    let batch = read(&source(FIXTURE));
    assert_eq!(batch.apply(&mut origin).unwrap(), (5, 0));
    let receipt = batch.receipt(&origin).unwrap().unwrap();
    let full = origin.export_vault(BACKUP_PASS, WHEN, true).unwrap();
    let path = std::env::temp_dir().join(format!("dv-rollback-{}.db", uuid::Uuid::new_v4()));
    let mut target = Store::open(&path).unwrap();
    let review = target.preview_vault(full, BACKUP_PASS, false).unwrap();
    let sql = rusqlite::Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER fault BEFORE INSERT ON task_import_members
        WHEN EXISTS(SELECT 1 FROM task_import_members)
        BEGIN SELECT RAISE(ABORT,'test failure'); END;",
    )
    .unwrap();
    assert!(target.apply_vault(&review, &[]).is_err());
    drop(target);
    let mut target = Store::open(&path).unwrap();
    assert!(target.tasks().unwrap().is_empty());
    assert_eq!(target.import_count().unwrap(), 0);
    sql.execute_batch("DROP TRIGGER fault;").unwrap();
    drop(sql);
    target.apply_vault(&review, &[]).unwrap();
    assert_eq!(
        target.recent_imports().unwrap(),
        std::slice::from_ref(&receipt)
    );
    target.set_import_trash(&receipt).unwrap();
    assert_eq!(target.hidden_tasks().unwrap().len(), 5);
    drop(target);
    std::fs::remove_file(path).unwrap();
}
